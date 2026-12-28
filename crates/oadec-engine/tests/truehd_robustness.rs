//! Round 8, WP3: what the TrueHD timing model keeps, what a duplicate access
//! unit is judged on, and what a decode writes when a restart header changes
//! the channels under one configuration.
//!
//! Every stream here is written by `oadec-synth` and cut and spliced at its
//! access units; a field moved by hand has its checks written again by
//! [`oadec_truehd::repair_stream`]. Nothing is a real stream and no number is
//! read back from a decoder to be compared with itself: each expected value
//! follows from the way the stream was put together.

use std::io;

use oadec_engine::api::{self, PcmOptions, PcmSink, Source, WavSpec};
use oadec_engine::scan;
use oadec_engine::stream::{
    Layout as StreamLayout, LayoutChange, PcmFrame, SinkResult, StreamEvent, StreamOptions,
    StreamSink, decode_reader,
};
use oadec_synth::recipe::{Made, find};
use oadec_synth::signal::noise;
use oadec_synth::{Above, Check, Coding, Family, Layout, Protection, Sixteen, Stream, UnitPlan};
use oadec_truehd::{
    AccessUnit, ChannelLabel, ConfigChange, Decoder, Error, MajorSync, MultiDecoder,
    OnConfigChange, PresentationKind, PresentationOut, RuleId, Section, StreamConfig, Strict,
    sixteen_channel_isf,
};

/// Samples in an access unit of every stream here (48 kHz).
const SPA: usize = 40;

/// A recipe of `oadec-synth`, made.
fn made(name: &str) -> Made {
    find(name)
        .unwrap_or_else(|| panic!("no recipe {name}"))
        .make()
}

/// The access units of a written stream.
fn units(stream: &Stream) -> Vec<Vec<u8>> {
    let ends = stream
        .unit_offsets
        .iter()
        .skip(1)
        .copied()
        .chain([stream.bytes.len()]);
    stream
        .unit_offsets
        .iter()
        .zip(ends)
        .map(|(&start, end)| stream.bytes[start..end].to_vec())
        .collect()
}

/// The access units of a recipe's stream.
fn units_of(made: &Made) -> Vec<Vec<u8>> {
    units(&made.stream().expect("the recipe writes"))
}

/// The units with every checksum a test's change reaches written again, as
/// one stream: a unit without a major sync is read under the one before it.
fn repaired(units: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut bytes = units.concat();
    let (_, count) = oadec_truehd::repair_stream(&mut bytes);
    assert_eq!(count, units.len(), "every unit repaired");
    let mut out = Vec::with_capacity(units.len());
    let mut at = 0;
    for unit in units {
        out.push(bytes[at..at + unit.len()].to_vec());
        at += unit.len();
    }
    out
}

/// The units with their input timing moved by `by` samples: the access
/// unit header's `input_timing` (TrueHD description section 4.1), its check
/// nibble written again.
fn input_moved(units: &[Vec<u8>], by: i16) -> Vec<Vec<u8>> {
    let moved: Vec<Vec<u8>> = units
        .iter()
        .map(|unit| {
            let mut unit = unit.clone();
            let timing = u16::from_be_bytes([unit[2], unit[3]]).wrapping_add_signed(by);
            unit[2..4].copy_from_slice(&timing.to_be_bytes());
            unit
        })
        .collect();
    repaired(&moved)
}

/// The major sync of the first unit.
fn first_sync(units: &[Vec<u8>]) -> MajorSync {
    AccessUnit::parse(&units[0], None)
        .expect("the first unit parses")
        .0
        .major_sync
        .expect("the first unit carries a major sync")
}

/// The presentations the first major sync carries.
fn presentations(units: &[Vec<u8>]) -> Vec<usize> {
    let config = StreamConfig::from_major_sync(&first_sync(units)).expect("a configuration");
    (0..4)
        .filter(|&p| config.presentations.kind(p) != PresentationKind::Invalid)
        .collect()
}

/// What a `Decoder` of presentation `p` alone made of `units`.
struct Alone {
    /// The units flagged as duplicates, by index.
    duplicates: Vec<usize>,
    /// The samples written, per channel.
    samples: usize,
    /// The samples of each unit, interleaved.
    pcm: Vec<Vec<i32>>,
    lossless_checks: u64,
    lossless_checks_skipped: u64,
    lossless_mismatches: u64,
    invalid_branches: usize,
}

fn alone(units: &[Vec<u8>], p: usize) -> Alone {
    let mut decoder = Decoder::new(&first_sync(units), p).expect("a decoder");
    let mut out = Alone {
        duplicates: Vec::new(),
        samples: 0,
        pcm: Vec::new(),
        lossless_checks: 0,
        lossless_checks_skipped: 0,
        lossless_mismatches: 0,
        invalid_branches: 0,
    };
    for (k, unit) in units.iter().enumerate() {
        let d = decoder
            .decode(unit)
            .unwrap_or_else(|e| panic!("presentation {p}, unit {k}: {e}"));
        if d.duplicate {
            out.duplicates.push(k);
        } else {
            out.samples += d.pcm.len();
        }
        out.pcm.push(
            d.pcm
                .iter()
                .flat_map(|row| row[..d.channels].iter().copied())
                .collect(),
        );
    }
    let stats = decoder.stats();
    out.lossless_checks = stats.lossless_checks;
    out.lossless_checks_skipped = stats.lossless_checks_skipped;
    out.lossless_mismatches = stats.lossless_mismatches;
    out.invalid_branches = decoder.timing().invalid_branches();
    out
}

/// The units flagged as duplicates by the one-pass decoder, per
/// presentation.
fn flagged_together(units: &[Vec<u8>], selected: &[usize]) -> Vec<(usize, Vec<usize>)> {
    let mut decoder = MultiDecoder::new(&first_sync(units), selected).expect("a decoder");
    let mut flagged: Vec<(usize, Vec<usize>)> = selected.iter().map(|&p| (p, Vec::new())).collect();
    for (k, unit) in units.iter().enumerate() {
        let decoded = decoder
            .decode_concealing(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
        for (p, units) in &mut flagged {
            if let Some(PresentationOut::Available { decoded: d, .. }) = decoded.presentation(*p)
                && d.duplicate
            {
                units.push(k);
            }
        }
    }
    flagged
}

/// The holdout-08 pattern of round 7: at a branch, an access unit with a
/// major sync restates the output time of the unit just before it, a unit
/// without one, and carries its samples again. The one Dolby decode of it
/// keeps the unit, and so does this decoder: the timing a duplicate is
/// judged on is that of the restart header before, which a unit without a
/// major sync does not have. Round 8 moves the judgement to the access unit
/// and keeps what it keeps (K8); this holds it.
///
/// The stream: units 0 to 11 of `plain`, a major sync every eight, then
/// `plain` written with a major sync in every unit from its unit 11 on: its
/// unit 11 states the output time of unit 11 of the first, and the samples.
#[test]
fn a_unit_repeated_at_a_branch_after_a_minor_sync_unit_is_kept() {
    let first = made("plain");
    let mut every = made("plain");
    every.layout.sync_interval = 1;
    let at = 12;
    assert_ne!(
        (at - 1) % first.layout.sync_interval,
        0,
        "the unit before the branch carries no major sync"
    );
    let mut spliced = units_of(&first)[..at].to_vec();
    spliced.extend_from_slice(&units_of(&every)[at - 1..]);
    let total = units_of(&first).len() + 1;
    assert_eq!(spliced.len(), total);

    for p in presentations(&spliced) {
        let d = alone(&spliced, p);
        assert_eq!(
            d.pcm[at],
            d.pcm[at - 1],
            "presentation {p}: the samples repeat"
        );
        assert!(
            d.duplicates.is_empty(),
            "presentation {p}: {:?}",
            d.duplicates
        );
        assert_eq!(d.samples, total * SPA, "presentation {p}");
    }
    let all = presentations(&spliced);
    for (p, flagged) in flagged_together(&spliced, &all) {
        assert!(
            flagged.is_empty(),
            "presentation {p} in one pass: {flagged:?}"
        );
    }
    // the unit restates the slot of the one before: an output jump back by
    // one unit, at a branch the scan judges there
    let scan = scan::scan_with(&Source::memory("spliced", spliced.concat()), 0).expect("scanned");
    let t = &scan.timing_stats;
    assert_eq!(t.output_jumps, 1, "{t:?}");
    assert_eq!(
        t.branches.iter().map(|b| b.unit).collect::<Vec<_>>(),
        [at as u64],
        "{t:?}"
    );
    assert_eq!(t.duplicate_candidates, 0, "{t:?}");
}

/// Parts of `plain`, each its first three units: a major sync opens every
/// part and the clocks of every part start where the recipe starts them, so
/// every part after the first is a timing jump of the same advance, a valid
/// seamless branch. The parts at `invalid` arrive a unit early (their input
/// timing moved back by one unit), which grows the advance at their branch
/// by a whole unit: all four conditions fail there, as at the one branch of
/// THD-T1, and the branch after it falls back and is valid again.
fn parts(count: usize, invalid: &[usize]) -> Vec<Vec<u8>> {
    let plain = units_of(&made("plain"));
    let part = &plain[..3];
    let early = input_moved(part, -(SPA as i16));
    (0..count)
        .flat_map(|j| {
            if invalid.contains(&j) {
                early.clone()
            } else {
                part.to_vec()
            }
        })
        .collect()
}

/// Branches past the 64 the report lists: every one is judged, an invalid
/// one is named where it is, the major syncs three units apart at each are
/// the bitstream that opens there and nothing else, and the first error is
/// the first invalid branch. A model that keeps fewer branches than it judges
/// has to keep all of this (round 8, P2, the review's design).
#[test]
fn branches_past_the_sixty_fourth_are_judged_and_open_a_bitstream() {
    let count = 70;
    let invalid = [3usize, 66];
    let stream = parts(count, &invalid).concat();
    for limit in [20, 0] {
        let scan =
            scan::scan_with(&Source::memory("parts", stream.clone()), limit).expect("scanned");
        let t = &scan.timing_stats;
        let branches = (count - 1) as u64;
        assert_eq!(
            t.valid_branches + t.invalid_branches,
            branches,
            "limit {limit}: {t:?}"
        );
        assert_eq!(t.invalid_branches, invalid.len() as u64, "limit {limit}");
        assert_eq!(
            scan.failures.invalid_branches,
            invalid.len() as u64,
            "limit {limit}"
        );
        assert_eq!(t.branches.len(), 64, "limit {limit}: the report lists 64");
        let tally = &scan.diag.tally;
        let named = tally
            .get(RuleId::TimingInvalidBranch)
            .expect("the invalid branches are named");
        assert_eq!(named.count, invalid.len() as u64, "limit {limit}");
        assert_eq!(
            named.first.at.unit,
            Some(3 * invalid[0] as u64),
            "limit {limit}"
        );
        assert_eq!(
            named.last.unit,
            Some(3 * invalid[1] as u64),
            "limit {limit}"
        );
        assert!(
            tally.get(RuleId::SyncMajorSyncSpacing).is_none(),
            "limit {limit}: {:?}",
            tally.get(RuleId::SyncMajorSyncSpacing)
        );
        let first = format!(
            "access unit {}: timing jump that is not a valid seamless branch",
            3 * invalid[0]
        );
        assert!(
            scan.first_error
                .as_deref()
                .is_some_and(|e| e.starts_with(&first)),
            "limit {limit}: {:?}",
            scan.first_error
        );
    }
}

/// The one invalid branch of a stream past the 64 the report lists is its
/// first error, as one among them is: `verify --json` gave none for it, and
/// failed the stream all the same (round 8, L2).
#[test]
fn an_invalid_branch_past_the_sixty_fourth_is_the_first_error() {
    let count = 70;
    let invalid = 66;
    let stream = parts(count, &[invalid]).concat();
    for limit in [20, 0] {
        let scan =
            scan::scan_with(&Source::memory("parts", stream.clone()), limit).expect("scanned");
        assert_eq!(scan.timing_stats.invalid_branches, 1, "limit {limit}");
        assert!(
            scan.timing_stats.branches.iter().all(|b| b.valid),
            "limit {limit}: the 64 listed are valid"
        );
        let first = format!(
            "access unit {}: timing jump that is not a valid seamless branch",
            3 * invalid
        );
        assert!(
            scan.first_error
                .as_deref()
                .is_some_and(|e| e.starts_with(&first)),
            "limit {limit}: {:?}",
            scan.first_error
        );
    }
}

/// A stream of `units` access units at 48 kHz, a block of 40 samples each,
/// every channel coded plainly and no matrix: a channel of 16-bit noise for
/// each of `seeds`, the first `first` of them (1 or 2) in the first
/// substream and the rest in a second. A major sync every eight units.
fn plainly(first: usize, seeds: &[u64], units: usize) -> Made {
    let mut layout = Layout::new(Family::TrueHd, 48_000, first);
    let above = seeds.len() - first;
    if above > 0 {
        layout.above = vec![Above::new(above)];
    }
    let plans = (0..units)
        .map(|_| {
            let unit = UnitPlan::uniform(&[SPA], &vec![Coding::default(); first]);
            if above > 0 {
                unit.over(UnitPlan::uniform(&[SPA], &vec![Coding::default(); above]))
            } else {
                unit
            }
        })
        .collect();
    let n = units * SPA;
    Made {
        layout,
        plans,
        pcm: seeds.iter().map(|&seed| noise(n, 16, seed)).collect(),
    }
}

/// The samples of unit `k` of `made`, its channels interleaved.
fn unit_pcm(made: &Made, k: usize) -> Vec<i32> {
    (k * SPA..(k + 1) * SPA)
        .flat_map(|n| made.pcm.iter().map(move |channel| channel[n]))
        .collect()
}

/// A duplicate access unit is one decision for the access unit, whatever
/// presentation is decoded, alone or beside others, so the presentations of
/// one stream are of one length (round 8, K8, P4-b; the branch is judged so
/// since round 6). The timing a duplicate is judged on is the access
/// unit's, but the samples that confirm it were each presentation's own, so
/// where the presentations disagreed on whether the samples repeat, one
/// dropped the unit and another kept it (R8-C, C5). The decision is the one
/// round 8 keeps (K8): a unit is dropped where its timing and its samples
/// repeat, and every substream of it the unit before, which a presentation
/// that does not read the substreams above it knows of their bytes (P4-b);
/// here the six channels do not repeat; a timing that repeats alone drops
/// nothing, as the one Dolby decode of such a branch dropped nothing (R7,
/// holdout-08).
///
/// The stream: units 0 to 8 of six channels in two substreams, then the
/// same stream from its unit 8 on with the four channels of the second
/// substream drawn anew. Unit 9 restates the output time of unit 8 in both
/// restart headers; the two channels of the first substream repeat, the six
/// do not.
#[test]
fn a_duplicate_is_judged_for_the_access_unit() {
    let first = plainly(2, &[1, 2, 3, 4, 5, 6], 24);
    let second = plainly(2, &[1, 2, 13, 14, 15, 16], 24);
    let at = 8;
    assert_eq!(
        at % first.layout.sync_interval,
        0,
        "unit 8 carries a major sync"
    );
    let mut spliced = units_of(&first)[..=at].to_vec();
    spliced.extend_from_slice(&units_of(&second)[at..]);
    let repeat = at + 1;

    // what the stream is: a candidate in each restart header of unit 9, two
    // channels that repeat unit 8 and six that do not
    let scan = scan::scan_with(&Source::memory("spliced", spliced.concat()), 0).expect("scanned");
    assert_eq!(
        scan.timing_stats.duplicate_candidates, 2,
        "{:?}",
        scan.timing_stats
    );
    let all = presentations(&spliced);
    let two = alone(&spliced, 0);
    let six = alone(&spliced, 1);
    assert_eq!(two.pcm[repeat], two.pcm[at], "the two channels repeat");
    assert_ne!(six.pcm[repeat], six.pcm[at], "the six do not");
    assert_eq!(
        six.pcm[repeat],
        unit_pcm(&second, at),
        "the six are those of the second stream"
    );

    let each: Vec<(usize, Vec<usize>)> = all
        .iter()
        .map(|&p| (p, alone(&spliced, p).duplicates))
        .collect();
    let together = flagged_together(&spliced, &all);
    for flags in [&each, &together] {
        let (p, decided) = &flags[0];
        for (q, other) in &flags[1..] {
            assert_eq!(
                other, decided,
                "presentations {p} and {q} judge the units apart: {flags:?}"
            );
        }
    }
    assert_eq!(each, together, "alone and beside the others");
    assert!(
        each.iter().all(|(_, flagged)| flagged.is_empty()),
        "the six channels do not repeat, and the unit is kept: {each:?}"
    );
    let lengths: Vec<usize> = all.iter().map(|&p| alone(&spliced, p).samples).collect();
    assert!(
        lengths.iter().all(|&n| n == lengths[0]),
        "presentations {all:?} are {lengths:?} samples long"
    );
}

/// A restart header at a timing jump that is not a valid seamless branch
/// closes a section whose check word spans the splice. The stream restarts
/// there (`timing.invalid_branch`, an error, which stays) and the samples
/// after it are right: the check word is excused there as at a valid branch
/// and counted as skipped, not as a second failure (round 8, P3-a, K9). It
/// used to fail, as at the one branch of THD-T1 (R8-C, C7).
///
/// The stream: units 0 to 7 of one stream of two channels, then units 8 on
/// of another of other samples, arriving a unit early: the advance grows by
/// a whole unit at unit 8, so the unit before it is delivered in no time,
/// which no data rate allows, and the advance steps by more than three
/// quarters of a unit. The restart
/// header of unit 16 closes a section of the second stream alone.
#[test]
fn the_lossless_check_is_excused_at_an_invalid_branch() {
    let first = plainly(2, &[1, 2], 24);
    let second = plainly(2, &[3, 4], 24);
    let at = 8;
    let mut spliced = units_of(&first)[..at].to_vec();
    spliced.extend(input_moved(&units_of(&second)[at..], -(SPA as i16)));
    for p in presentations(&spliced) {
        let d = alone(&spliced, p);
        assert_eq!(d.invalid_branches, 1, "presentation {p}");
        for k in at..spliced.len() {
            assert_eq!(d.pcm[k], unit_pcm(&second, k), "presentation {p}, unit {k}");
        }
        assert_eq!(
            (
                d.lossless_checks,
                d.lossless_checks_skipped,
                d.lossless_mismatches
            ),
            (1, 1, 0),
            "presentation {p}: check words compared, excused and failed"
        );
    }
}

/// What a decode handed its sink: each `begin`, and the length of each
/// `write` after it.
#[derive(Default)]
struct Told {
    parts: Vec<(WavSpec, Vec<usize>)>,
}

impl PcmSink for Told {
    fn states_the_channels(&self) -> bool {
        true
    }

    fn begin(&mut self, spec: WavSpec) -> io::Result<()> {
        self.parts.push((spec, Vec::new()));
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.parts
            .last_mut()
            .expect("a write after a begin")
            .1
            .push(bytes.len());
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn nothing(&mut self) {}
}

/// A decode of `presentation` of `units` to samples as `oadec decode`
/// makes it by default: what the sink was told, what was said on stderr,
/// and the exit code.
fn decoded(units: &[Vec<u8>], presentation: Option<usize>) -> (Told, String, u8) {
    let source = Source::memory("stream", units.concat());
    let mut told = Told::default();
    let mut said = Vec::new();
    let options = PcmOptions {
        presentation,
        ..PcmOptions::default()
    };
    let pcm = api::decode_pcm(&source, &options, &mut told, &mut said).expect("decoded");
    pcm.print_summary(&mut io::sink(), &mut said).expect("said");
    let code = pcm.findings().expect("checked").verdict().exit_code();
    (told, String::from_utf8_lossy(&said).into_owned(), code)
}

/// Channels of the object presentation before the change, and after it:
/// the eight of the three substreams under it and four objects, then two.
const BEFORE: usize = 12;
const AFTER: usize = 10;

/// The object presentation, the one over all four substreams.
const OBJECTS: usize = 3;

/// A stream of `units` access units of four substreams, 2 + 4 + 2 +
/// `objects` channels, coded as [`plainly`] codes them, whose major sync
/// says that the 16-channel presentation is of dynamic objects and how
/// many; the samples drawn from seeds from `seed` on, a seed a channel.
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

/// Sixteen units of twelve channels in the object presentation, then
/// sixteen of ten, each part a stream of its own: the major syncs of both
/// declare one configuration (four substreams, the same `substream_info`,
/// 48 kHz, 40 samples a unit; what they say of the 16-channel presentation
/// is no part of it), and the restart headers of the fourth substream say
/// that its channels went from four to two. Returns the units and the first
/// of ten channels.
fn twelve_then_ten() -> (Vec<Vec<u8>>, usize) {
    let twelve = units_of(&with_objects(BEFORE - 8, 1, 16));
    let ten = units_of(&with_objects(AFTER - 8, 101, 16));
    let a = StreamConfig::from_major_sync(&first_sync(&twelve)).expect("a configuration");
    let b = StreamConfig::from_major_sync(&first_sync(&ten)).expect("a configuration");
    assert_eq!(a.incompatible_with(&b), None, "one configuration");
    let at = twelve.len();
    ([twelve, ten].concat(), at)
}

/// A restart header changes the channels under one configuration: every
/// unit a decode writes is written under a header that says its channels
/// (K10, option (a), below), and the decode to one file is not clean. The units of ten channels used to be written
/// under the header of twelve, an output no reader can take apart (R8-C,
/// C15).
#[test]
fn a_channel_count_change_under_one_configuration_is_not_written_under_the_old_header() {
    let (units, at) = twelve_then_ten();
    let (told, said, code) = decoded(&units, Some(OBJECTS));
    let mut unit = 0;
    for (spec, writes) in &told.parts {
        for &bytes in writes {
            assert_eq!(
                bytes,
                SPA * usize::from(spec.channels) * 3,
                "unit {unit} written under a header of {} channels: {said}",
                spec.channels
            );
            unit += 1;
        }
    }
    assert!(unit >= at, "{unit} units written, {at} before the change");
    assert_eq!(code, 7, "{said}");
}

/// What a decode of a stream as it arrives told its sink.
#[derive(Default)]
struct Streamed {
    events: Vec<StreamEvent>,
    bytes: usize,
    /// The shape of the samples in force: what the last `Opened`, or the
    /// last change that went on, said.
    layout: Option<StreamLayout>,
    /// Each unit of samples told: its unit, its bytes, and the shape in
    /// force when it was told.
    frames: Vec<(u64, usize, Option<StreamLayout>)>,
}

impl StreamSink for Streamed {
    fn event(&mut self, event: &StreamEvent) -> SinkResult {
        match event {
            StreamEvent::Opened { layout, .. } => self.layout = Some(*layout),
            StreamEvent::ConfigChange { new: Some(new), .. } => self.layout = Some(*new),
            _ => {}
        }
        self.events.push(event.clone());
        Ok(())
    }

    fn pcm(&mut self, frame: PcmFrame<'_>) -> SinkResult {
        self.bytes += frame.bytes.len();
        self.frames
            .push((frame.unit, frame.bytes.len(), self.layout));
        Ok(())
    }
}

impl Streamed {
    /// Every unit of samples told is a unit of the channels of the shape in
    /// force when it was told.
    fn each_unit_under_its_shape(&self) {
        for &(unit, bytes, layout) in &self.frames {
            let layout = layout.unwrap_or_else(|| panic!("unit {unit} told before any shape"));
            assert_eq!(
                bytes,
                SPA * usize::from(layout.channels) * 3,
                "unit {unit} told under a shape of {} channels",
                layout.channels
            );
        }
    }

    /// The shape unit `unit` was told under.
    fn shape_of(&self, unit: u64) -> Option<StreamLayout> {
        self.frames
            .iter()
            .find(|(u, _, _)| *u == unit)
            .and_then(|(_, _, layout)| *layout)
    }
}

/// A change a decode as the stream arrives told: its unit, what changed,
/// and the channels after it if the decode went on.
type Change = (u64, String, Option<u16>);

/// Presentation `presentation` of `units` decoded as they arrive, a change
/// met as `policy` says: what the sink was told, and the exit code.
fn streamed_of(
    units: &[Vec<u8>],
    presentation: usize,
    policy: LayoutChange,
) -> (Streamed, Vec<Change>, u8) {
    let mut options = StreamOptions::new("stream");
    options.pcm.presentation = Some(presentation);
    options.on_layout_change = Some(policy);
    let mut sink = Streamed::default();
    let end = decode_reader(
        Box::new(io::Cursor::new(units.concat())),
        options,
        &mut sink,
    )
    .expect("decoded");
    let changes = sink
        .events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ConfigChange {
                unit, what, new, ..
            } => Some((*unit, what.clone(), new.map(|layout| layout.channels))),
            _ => None,
        })
        .collect();
    (sink, changes, end.findings.verdict().exit_code())
}

/// The object presentation of `units` decoded as they arrive, a change met
/// as `policy` says: the
/// changes told, the bytes of samples and the exit code.
fn streamed(units: &[Vec<u8>], policy: LayoutChange) -> (Vec<Change>, usize, u8) {
    let (sink, changes, code) = streamed_of(units, OBJECTS, policy);
    sink.each_unit_under_its_shape();
    (changes, sink.bytes, code)
}

/// Every unit a decode to a file wrote is a unit of the channels of the
/// header it was written under.
fn each_unit_under_its_header(told: &Told, said: &str) -> usize {
    let mut unit = 0;
    for (spec, writes) in &told.parts {
        for &bytes in writes {
            assert_eq!(
                bytes,
                SPA * usize::from(spec.channels) * 3,
                "unit {unit} written under a header of {} channels: {said}",
                spec.channels
            );
            unit += 1;
        }
    }
    unit
}

/// K10, option (a), the one round 8 takes: a channel count a restart header
/// changes under one configuration is a change of configuration, as one a
/// major sync makes, named "the channel count". A decode to a file ends its
/// output at the unit and says so (exit 7); a decode that splits at a change
/// writes the units after it as a part of their own, of ten channels, and is
/// clean (exit 0); `verify` names it `config.changed` at the unit (exit 7).
#[test]
fn option_a_a_channel_count_change_is_a_change_of_configuration() {
    let (units, at) = twelve_then_ten();
    let (told, said, code) = decoded(&units, Some(OBJECTS));
    assert_eq!(told.parts.len(), 1, "{said}");
    assert_eq!(usize::from(told.parts[0].0.channels), BEFORE, "{said}");
    assert_eq!(told.parts[0].1, vec![SPA * BEFORE * 3; at], "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} "))
            && said.contains("the channel count"),
        "{said}"
    );
    assert_eq!(code, 7, "{said}");

    let (changes, bytes, code) = streamed(&units, LayoutChange::Split);
    assert_eq!(
        changes,
        [(
            at as u64,
            "the channel count".to_string(),
            Some(AFTER as u16)
        )]
    );
    assert_eq!(
        bytes,
        at * SPA * BEFORE * 3 + (units.len() - at) * SPA * AFTER * 3
    );
    assert_eq!(code, 0);

    let scan = scan::scan_with(&Source::memory("stream", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!((changed.count, changed.first.at.unit), (1, Some(at as u64)));
}

/// Writes `n` bits of `value` at bit `at` of `bytes`, the most significant
/// first.
fn put_bits(bytes: &mut [u8], at: usize, n: usize, value: u32) {
    for i in 0..n {
        let bit = at + i;
        let mask = 0x80 >> (bit % 8);
        if (value >> (n - 1 - i)) & 1 == 1 {
            bytes[bit / 8] |= mask;
        } else {
            bytes[bit / 8] &= !mask;
        }
    }
}

/// The bit of an access unit at which `6ch_decoder_channel_assignment` of
/// its major sync begins: behind the unit's 32-bit header, the 32-bit
/// format sync, and the sampling frequency (4 bits), the two multichannel
/// types (1 each), two reserved bits and the two- and six-channel modifiers
/// (2 each) of `format_info` (TrueHD description section 4.2).
const SIX_ASSIGNMENT_BIT: usize = 32 + 32 + 4 + 1 + 1 + 2 + 2 + 2;

/// The assignment of the six channels a stream declares first: L, R, C,
/// LFE, Ls, Rs (bits 0 to 3).
const SIX_FIRST: u32 = 0b01111;

/// The one it changes to, of as many channels: L, R, Ls, Rs, Tfl, Tfr
/// (bits 0, 3 and 4).
const SIX_THEN: u32 = 0b11001;

/// The six-channel assignment a major sync declares changes at unit 8, the
/// count of channels staying six, under one configuration: the units after
/// it are not written under the channel mask of the first assignment: the
/// output ends there, or a part of its own begins with the mask of the new
/// one (K10, option (a); X-C, P5), and `verify` names the change. They used
/// to be written under the labels of the first major sync.
#[test]
fn a_channel_assignment_change_under_one_configuration_is_not_written_under_the_old_mask() {
    let six = units_of(&plainly(2, &[1, 2, 3, 4, 5, 6], 24));
    let at = 8;
    let mut moved = six.clone();
    for unit in &mut moved[at..] {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            put_bits(unit, SIX_ASSIGNMENT_BIT, 5, SIX_THEN);
        }
    }
    let moved = repaired(&moved);
    let mut declared = Vec::new();
    for (k, unit) in moved.iter().enumerate() {
        if let Ok((au, _)) = AccessUnit::parse(unit, None)
            && let Some(ms) = au.major_sync
        {
            declared.push((k, u32::from(ms.format_info.sixch_channel_assignment)));
        }
    }
    assert_eq!(
        declared,
        [(0, SIX_FIRST), (8, SIX_THEN), (16, SIX_THEN)],
        "the major syncs"
    );
    let a = StreamConfig::from_major_sync(&first_sync(&moved)).expect("a configuration");
    let b = StreamConfig::from_major_sync(&first_sync(&moved[at..])).expect("a configuration");
    assert_eq!(a.incompatible_with(&b), None, "one configuration");

    assignment_changed_at(&moved, 1, at);

    // `verify` names a change of the first major sync's format, as it did,
    // and a change back to it, which is a change of the channels of the
    // one before (round 8): the assignment goes back at unit 16
    let back = {
        let mut back = moved.clone();
        put_bits(&mut back[2 * at], SIX_ASSIGNMENT_BIT, 5, SIX_FIRST);
        repaired(&back)
    };
    let scan = scan::scan_with(&Source::memory("back", back.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    let named: Vec<_> = changed
        .listed
        .iter()
        .map(|f| {
            (
                f.at.unit,
                f.message.contains("the channel assignment changes"),
            )
        })
        .collect();
    assert_eq!(
        named,
        [(Some(at as u64), false), (Some(2 * at as u64), true)],
        "{changed:?}"
    );
}

/// What a change of the channel assignment of presentation `p` at unit
/// `at` of `units` comes to, under one configuration and as many channels
/// (K10, option (a)): a decode to a file writes the units before it and
/// stops there, saying so (exit 7); a decode that splits writes the units
/// from it on as a part of their own, under the mask of the new assignment
/// where a mask names the channels, and is clean; nothing is written under
/// a header of other channels.
fn assignment_changed_at(units: &[Vec<u8>], p: usize, at: usize) {
    let (told, said, code) = decoded(units, Some(p));
    assert_eq!(code, 7, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} "))
            && said.contains(ConfigChange::CHANNEL_ASSIGNMENT),
        "{said}"
    );
    assert_eq!(each_unit_under_its_header(&told, &said), at, "{said}");

    let (sink, changes, code) = streamed_of(units, p, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    let told: Vec<(u64, &str)> = changes.iter().map(|(u, w, _)| (*u, w.as_str())).collect();
    assert_eq!(told, [(at as u64, ConfigChange::CHANNEL_ASSIGNMENT)]);
    let first = sink.shape_of(0).expect("unit 0 told").mask;
    for unit in at..units.len() {
        let shape = sink
            .shape_of(unit as u64)
            .unwrap_or_else(|| panic!("unit {unit} told"));
        // the objects have no bit, and a mask of them names nothing
        assert!(
            first == 0 || shape.mask != first,
            "unit {unit} told under the mask of the first assignment"
        );
    }
    assert_eq!(code, 0);
}

/// The units of `made` before `at`, then those of `then` from `at` on: two
/// streams of one timeline and one configuration, the major sync of the
/// second saying of its channels what the first does not.
fn spliced_at(made: &Made, then: &Made, at: usize) -> Vec<Vec<u8>> {
    let mut units = units_of(made)[..at].to_vec();
    units.extend_from_slice(&units_of(then)[at..]);
    let a = StreamConfig::from_major_sync(&first_sync(&units)).expect("a configuration");
    let b = StreamConfig::from_major_sync(&first_sync(&units[at..])).expect("a configuration");
    assert_eq!(a.incompatible_with(&b), None, "one configuration");
    units
}

/// A stream of `units` access units of three substreams, 2 + 4 + 2
/// channels, coded as [`plainly`] codes them: the eight-channel
/// presentation.
fn eight(units: usize) -> Made {
    let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
    layout.above = vec![Above::new(4), Above::new(2)];
    let plain = |n: usize| vec![Coding::default(); n];
    let plan = UnitPlan::uniform(&[SPA], &plain(2))
        .over(UnitPlan::uniform(&[SPA], &plain(4)))
        .over(UnitPlan::uniform(&[SPA], &plain(2)));
    let n = units * SPA;
    Made {
        layout,
        plans: vec![plan; units],
        pcm: (0..8).map(|ch| noise(n, 16, 40 + ch)).collect(),
    }
}

/// The bit of an access unit at which `8ch_decoder_channel_assignment` of
/// its major sync begins: behind the six-channel assignment (5 bits) and
/// the eight-channel modifier (2) of `format_info` (TrueHD description
/// section 4.2).
const EIGHT_ASSIGNMENT_BIT: usize = SIX_ASSIGNMENT_BIT + 5 + 2;

/// The bit of an access unit at which the `flags` of its major sync begin:
/// behind the unit's header, the format sync, `format_info` and the
/// signature (32, 32, 32 and 16 bits).
const FLAGS_BIT: usize = 32 + 32 + 32 + 16;

/// An eight-channel assignment of eight channels whose fifth pair reads as
/// the top front pair, or as the top side pair where the major sync
/// restricts the assignment (`flags` bit 11): L, R, C, LFE, Ls, Rs and the
/// pair (bits 0 to 4).
const EIGHT_WITH_A_PAIR_ABOVE: u32 = 0b1_1111;

/// The eight-channel assignment of eight channels is read otherwise from
/// unit 8 on, where the major sync starts to restrict it (`flags` bit 11,
/// `FLAG_RESTRICTED_8CH`): the same bits name the top side pair, not the
/// top front one. The channels are as many, and the configuration one: the
/// units after it are not written under the mask of the first reading.
#[test]
fn an_eight_channel_assignment_read_otherwise_is_a_change_of_it() {
    let at = 8;
    let mut units = units_of(&eight(24));
    for (k, unit) in units.iter_mut().enumerate() {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            put_bits(unit, EIGHT_ASSIGNMENT_BIT, 13, EIGHT_WITH_A_PAIR_ABOVE);
            let restricted = u32::from(k >= at);
            put_bits(unit, FLAGS_BIT + 15 - 11, 1, restricted);
        }
    }
    let units = repaired(&units);
    let flags: Vec<(usize, bool)> = units
        .iter()
        .enumerate()
        .filter_map(|(k, unit)| {
            let ms = AccessUnit::parse(unit, None).ok()?.0.major_sync?;
            assert_eq!(
                u32::from(ms.format_info.eightch_channel_assignment),
                EIGHT_WITH_A_PAIR_ABOVE
            );
            Some((k, ms.flags & oadec_truehd::sync::FLAG_RESTRICTED_8CH != 0))
        })
        .collect();
    assert_eq!(
        flags,
        [(0, false), (8, true), (16, true)],
        "the major syncs"
    );
    assignment_changed_at(&units, 2, at);
}

/// The object presentation of `objects` dynamic objects over a bed of
/// loudspeaker channels `bed` (`16ch_channel_assignment`), as
/// [`with_objects`] writes it otherwise.
fn objects_over(bed: u16, objects: usize, units: usize) -> Made {
    let mut made = with_objects(objects, 1, units);
    let sixteen = made
        .layout
        .sixteen
        .as_mut()
        .expect("the 16-channel presentation");
    sixteen.content_description = 0b101;
    sixteen.assignment = bed;
    made
}

/// The bed of the object presentation that its major sync declares changes
/// at unit 16, its channels as many: L, R, C and LFE, then L, R, LFE, Ls
/// and Rs. What the object presentation's channels are is what its major
/// sync says (`16ch_channel_assignment`, TrueHD description section 4.4),
/// as for the six and eight: the units after it are not written under the
/// mask of the first bed, and `verify` names the change.
#[test]
fn a_change_of_the_bed_of_the_object_presentation_is_a_change_of_its_assignment() {
    let at = 16;
    let first = objects_over(0b111, BEFORE - 8, 32);
    let then = objects_over(0b1101, BEFORE - 8, 32);
    let units = spliced_at(&first, &then, at);
    assignment_changed_at(&units, OBJECTS, at);
    relabelled_at(&units, &first, &then, at);
    let scan = scan::scan_with(&Source::memory("bed", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!((changed.count, changed.first.at.unit), (1, Some(at as u64)));
}

/// The bit of an access unit at which the DVD-Audio channel assignment of
/// its major sync begins: behind the unit's header, the format sync, the
/// four codes of word size and rate (4 bits each) and eleven bits.
const FBB_ASSIGNMENT_BIT: usize = 32 + 32 + 16 + 11;

/// A DVD-Audio (FBB) stream whose channel assignment changes at unit 8:
/// what its channels are is what its major sync says (`docs/truehd.md`,
/// FBB), so the units after it are not written under the mask of the
/// first, and `verify` names the change. `oadec-synth` writes the syntax
/// with one or two channels, whose assignments (0 and 1) differ in their
/// count; the stream goes on with two channels under the assignment of
/// one, which is what the decoder is held to: the major sync assigns its
/// channels otherwise.
#[test]
fn a_change_of_the_assignment_of_a_dvd_audio_stream_is_a_change_of_it() {
    let at = 8;
    let mut units = units_of(&made("mlp-plain"));
    for unit in &mut units[at..] {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            // assignment 1, left and right, to 0, the centre
            put_bits(unit, FBB_ASSIGNMENT_BIT, 5, 0);
        }
    }
    let units = repaired(&units);
    let assignments: Vec<(usize, u8)> = units
        .iter()
        .enumerate()
        .filter_map(|(k, unit)| {
            let ms = AccessUnit::parse(unit, None).ok()?.0.major_sync?;
            Some((k, ms.fbb?.channel_assignment))
        })
        .collect();
    assert_eq!(assignments, [(0, 1), (8, 0), (16, 0)], "the major syncs");
    assignment_changed_at(&units, 0, at);
    let scan = scan::scan_with(&Source::memory("fbb", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!(changed.first.at.unit, Some(at as u64));
}

/// The unit that changes the six-channel assignment repeats the unit
/// before it, every substream segment byte for byte, and is dropped as a
/// duplicate: the change it carries is not dropped with it. A decode that
/// splits begins the part of the new assignment at the next unit it
/// writes, and writes nothing of the new one under the old mask.
#[test]
fn a_change_carried_by_a_duplicate_begins_the_next_part_written() {
    let six = units_of(&plainly(2, &[1, 2, 3, 4, 5, 6], 24));
    let at = 8;
    let mut units = six[..=at].to_vec();
    let mut again = six[at].clone();
    put_bits(&mut again, SIX_ASSIGNMENT_BIT, 5, SIX_THEN);
    units.push(again);
    for unit in &six[at + 1..] {
        let mut unit = unit.clone();
        if AccessUnit::parse(&unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            put_bits(&mut unit, SIX_ASSIGNMENT_BIT, 5, SIX_THEN);
        }
        units.push(unit);
    }
    let units = repaired(&units);
    let repeat = at + 1;
    let mut decoder = Decoder::new(&first_sync(&units), 1).expect("a decoder");
    decoder.on_config_change(OnConfigChange::Continue);
    let duplicates: Vec<usize> = units
        .iter()
        .enumerate()
        .filter(|(k, unit)| {
            decoder
                .decode(unit)
                .unwrap_or_else(|e| panic!("unit {k}: {e}"))
                .duplicate
        })
        .map(|(k, _)| k)
        .collect();
    assert_eq!(duplicates, [repeat], "the unit that changes is a duplicate");

    let (sink, changes, _) = streamed_of(&units, 1, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    let told: Vec<&str> = changes.iter().map(|(_, w, _)| w.as_str()).collect();
    assert_eq!(told, [ConfigChange::CHANNEL_ASSIGNMENT], "{changes:?}");
    assert_eq!(
        changes[0].0,
        repeat as u64 + 1,
        "told at the next unit written"
    );
    let first = sink.shape_of(0).expect("unit 0 told").mask;
    for unit in repeat + 1..units.len() {
        let shape = sink
            .shape_of(unit as u64)
            .unwrap_or_else(|| panic!("unit {unit} told"));
        assert_ne!(shape.mask, first, "unit {unit} under the first mask");
    }
}

/// A change of the channels of one presentation stops that presentation
/// alone: in one pass of every presentation (`decode -p all`, a
/// `MultiDecoder`) each comes to what a decode of its own comes to, the
/// three under the object presentation decoded to the end, and the object
/// presentation stopped at the unit whose restart header changes its
/// channels.
#[test]
fn a_change_of_one_presentation_s_channels_stops_it_alone() {
    let (units, at) = twelve_then_ten();
    let all = presentations(&units);
    assert_eq!(all, [0, 1, 2, OBJECTS]);
    let mut multi = MultiDecoder::new(&first_sync(&units), &all).expect("a decoder");
    for (k, unit) in units.iter().enumerate() {
        let d = multi
            .decode(unit)
            .unwrap_or_else(|e| panic!("unit {k}: one presentation's change stopped all: {e}"));
        for &p in &all {
            match d.presentation(p) {
                Some(Strict::Samples(_)) if p != OBJECTS || k < at => {}
                Some(Strict::Fault(Error::ConfigChanged { what }))
                    if p == OBJECTS && k >= at && *what == ConfigChange::CHANNEL_COUNT => {}
                other => panic!("unit {k}, presentation {p}: {other:?}"),
            }
        }
    }

    // each file of `decode -p all` holds what `decode -p N` writes
    let dir = std::env::temp_dir().join(format!("oadec-r8-every-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let base = dir.join("every.pcm");
    let mut said = Vec::new();
    oadec_engine::decode::run_every(
        &Source::memory("stream", units.concat()),
        &base,
        oadec_engine::output::PcmForm::of(oadec_engine::output::Container::Pcm),
        oadec_engine::decode::Order::Stream,
        false,
        oadec_engine::burst::OnBurst::Mute,
        false,
        &mut said,
    )
    .expect("decoded");
    let said = String::from_utf8_lossy(&said).into_owned();
    for &p in &all {
        let mut path = oadec_engine::decode::presentation_file(&base, p);
        if p == OBJECTS {
            // the one that stopped lacks what came after
            assert!(!path.exists());
            path.set_extension("partial.pcm");
        }
        let len = std::fs::metadata(&path).expect("written").len() as usize;
        let (told, own, _) = decoded(&units, Some(p));
        let written: usize = told.parts.iter().flat_map(|(_, w)| w).sum();
        assert_eq!(len, written, "presentation {p}: {said}\n{own}");
        let channels = [2, 6, 8, BEFORE][p];
        let units_written = if p == OBJECTS { at } else { units.len() };
        assert_eq!(len, units_written * SPA * channels * 3, "presentation {p}");
        std::fs::remove_file(&path).expect("removed");
    }
    std::fs::remove_dir(&dir).ok();
    assert_eq!(said.matches("stopped at access unit").count(), 1, "{said}");
}

/// `units` with the segment of substream `s` of unit `k` replaced by
/// `segment` (a whole number of 16-bit words): the directory's end
/// pointers and the unit's length moved to it, every checksum written
/// again.
fn with_segment(units: &[Vec<u8>], k: usize, s: usize, segment: &[u8]) -> Vec<Vec<u8>> {
    assert!(segment.len().is_multiple_of(2));
    let unit = &units[k];
    let config = StreamConfig::from_major_sync(&first_sync(units)).expect("a configuration");
    let (au, _) = AccessUnit::parse(unit, Some(&config)).expect("the unit parses");
    assert!(au.directory.iter().all(|e| !e.extra_word));
    let n = au.directory.len();
    let dir = au.segments_start - 2 * n;
    let old = au.segment_range(s);
    let mut new = unit[..old.start].to_vec();
    new.extend_from_slice(segment);
    new.extend_from_slice(&unit[old.end..]);
    let moved = segment.len() as i64 - old.len() as i64;
    for i in s..n {
        let at = dir + 2 * i;
        let word = u16::from_be_bytes([new[at], new[at + 1]]);
        let end = i64::from(word & 0x0FFF) + moved / 2;
        let word = (word & 0xF000) | u16::try_from(end).expect("an end pointer");
        new[at..at + 2].copy_from_slice(&word.to_be_bytes());
    }
    let words = u16::try_from(new.len() / 2).expect("a length");
    let head = (u16::from_be_bytes([new[0], new[1]]) & 0xF000) | words;
    new[..2].copy_from_slice(&head.to_be_bytes());
    let mut units = units.to_vec();
    units[k] = new;
    repaired(&units)
}

/// The bits `from..to` of `bytes`.
fn bits_of(bytes: &[u8], from: usize, to: usize) -> Vec<bool> {
    (from..to)
        .map(|bit| bytes[bit / 8] & (0x80 >> (bit % 8)) != 0)
        .collect()
}

/// `bits` packed into bytes, the last zero-filled to a whole 16-bit word,
/// and `trailer` bytes of zero behind them.
fn packed(bits: &[bool], trailer: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; bits.len().div_ceil(16) * 2];
    for (i, &bit) in bits.iter().enumerate() {
        if bit {
            bytes[i / 8] |= 0x80 >> (i % 8);
        }
    }
    bytes.resize(bytes.len() + trailer, 0);
    bytes
}

/// The object presentation of [`with_objects`], each unit in two blocks of
/// twenty samples in every substream, its fourth substream protecting its
/// blocks (`error_protect`): each of its blocks ends with a check byte,
/// which says where the block ends.
fn objects_in_two_blocks(objects: usize, seed: u64, units: usize) -> Stream {
    let mut made = with_objects(objects, seed, units);
    made.layout.above[2].protection = Some(Protection {
        counted_beyond_the_data: 0,
        check: Check::HeaderCrc,
    });
    let halves = [SPA / 2, SPA / 2];
    let plain = |n: usize| vec![Coding::default(); n];
    let plan = UnitPlan::uniform(&halves, &plain(2))
        .over(UnitPlan::uniform(&halves, &plain(4)))
        .over(UnitPlan::uniform(&halves, &plain(2)))
        .over(UnitPlan::uniform(&halves, &plain(objects)));
    made.plans = vec![plan; units];
    made.stream().expect("the stream writes")
}

/// Where block `block` of substream `s` of unit `k` of `stream` lies, in
/// bits of the stream: from its first bit to the one after its check byte,
/// before the bit that says whether it is the last.
fn block_bits(stream: &Stream, k: usize, s: usize, block: usize) -> (usize, usize) {
    let spans: Vec<_> = stream
        .blocks
        .iter()
        .filter(|b| b.unit == k && b.substream == s)
        .collect();
    let start = if block == 0 {
        spans[0].segment.0 * 8
    } else {
        spans[block - 1].check.expect("a protected block") + 8 + 1
    };
    (start, spans[block].check.expect("a protected block") + 8)
}

/// Sixteen units of twelve channels, then sixteen of ten, as
/// [`twelve_then_ten`] makes them, in two blocks a unit; the fourth
/// substream of unit 16 is the first block of a unit of twelve channels,
/// which carries no restart header, then the first block of the first
/// unit of ten, which carries the one that says ten: a restart header in
/// the second block of its segment. Each block is followed by the bit that
/// says whether it is the segment's last. Returns the units and unit 16.
fn ten_in_the_second_block() -> (Vec<Vec<u8>>, usize) {
    restart_in_the_second_block(AFTER)
}

fn restart_in_the_second_block(channels: usize) -> (Vec<Vec<u8>>, usize) {
    let twelve = objects_in_two_blocks(BEFORE - 8, 1, 16);
    let ten = objects_in_two_blocks(channels - 8, 101, 16);
    let (a, b) = (units(&twelve), units(&ten));
    let at = a.len();
    let (from, to) = block_bits(&twelve, 1, 3, 0);
    let mut bits = bits_of(&twelve.bytes, from, to);
    bits.push(false);
    let (from, to) = block_bits(&ten, 0, 3, 0);
    bits.extend(bits_of(&ten.bytes, from, to));
    bits.push(true);
    let blocks = ten
        .blocks
        .iter()
        .filter(|s| s.unit == 0 && s.substream == 3)
        .count();
    let last = block_bits(&ten, 0, 3, blocks - 1).1;
    let segment = ten
        .blocks
        .iter()
        .find(|s| s.unit == 0 && s.substream == 3)
        .expect("a block")
        .segment;
    let trailer = segment.1 - (last + 1).div_ceil(16) * 2;
    let units = [a, b].concat();
    (with_segment(&units, at, 3, &packed(&bits, trailer)), at)
}

/// The restart header that changes the channels of the object
/// presentation is in the second block of its segment, which a decoder
/// knows of only once the first is read: nothing of the ten channels is
/// written under the header of twelve, whether the decode stops there or
/// splits, and `verify` names the change at that unit.
#[test]
fn a_channel_count_changed_in_a_later_block_is_met() {
    let (units, at) = ten_in_the_second_block();
    let (told, said, code) = decoded(&units, Some(OBJECTS));
    assert_eq!(code, 7, "{said}");
    assert_eq!(each_unit_under_its_header(&told, &said), at, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} ")),
        "{said}"
    );

    let (sink, changes, _) = streamed_of(&units, OBJECTS, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    assert_eq!(
        changes,
        [(
            at as u64,
            ConfigChange::CHANNEL_COUNT.to_string(),
            Some(AFTER as u16)
        )]
    );

    let scan = scan::scan_with(&Source::memory("later", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!((changed.count, changed.first.at.unit), (1, Some(at as u64)));
}

/// The clock of a substream is read from its restart header in whichever
/// block that stands: a scan of the units above has the jumps of a stream
/// with every header in the first block.
#[test]
fn the_timing_of_a_restart_in_a_later_block_is_read() {
    let (late, at) = restart_in_the_second_block(BEFORE);
    let twelve = units(&objects_in_two_blocks(BEFORE - 8, 1, 16));
    let first = [
        &twelve[..],
        &units(&objects_in_two_blocks(BEFORE - 8, 101, 16)),
    ]
    .concat();
    assert_eq!((late.len(), at), (first.len(), twelve.len()));
    let timing = |units: &[Vec<u8>]| {
        let scan = scan::scan_with(&Source::memory("late", units.concat()), 0).expect("scanned");
        let t = scan.timing_stats;
        (t.output_jumps, t.duplicate_candidates, t.invalid_branches)
    };
    assert_eq!(timing(&first).0, 4, "one of each substream");
    assert_eq!(timing(&late), timing(&first));
}

/// A damaged segment says the same of the clock to the metadata-only decode as
/// to a decode of the audio: a restart header counts where its own check
/// holds, and both find the same parts missing.
#[test]
fn metadata_reads_the_clock_of_a_damaged_segment_as_the_audio_does() {
    let sound = units_of(&with_objects(BEFORE - 8, 1, 32));
    let mut lost = sound.clone();
    lost.drain(12..15);
    let missing = |units: &[Vec<u8>], metadata_only| {
        let source = Source::memory("header", units.concat());
        let dir = std::env::temp_dir().join(format!("oadec-header-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let options = api::ObjectOptions {
            metadata_only,
            ..api::ObjectOptions::default()
        };
        let base = dir.join("scene");
        let done = api::decode_objects(&source, &base, &options, &mut Vec::new()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let parts = done.findings().unwrap().missing().to_vec();
        parts
            .iter()
            .map(|m| (m.byte_offset, m.sample, m.samples))
            .collect::<Vec<_>>()
    };
    for (units, at) in [(&sound, 16), (&lost, 13)] {
        let config = StreamConfig::from_major_sync(&first_sync(units)).unwrap();
        let (au, _) = AccessUnit::parse(&units[at], Some(&config)).unwrap();
        assert!(!au.directory[0].restart_nonexistent, "a restart header");
        let segment = au.segment_range(0);
        // two flags and the sync word before it; and the samples after it
        for bit in (16..32).chain([segment.len() * 8 - 40]) {
            let mut units = units.clone();
            units[at][segment.start + bit / 8] ^= 0x80 >> (bit % 8);
            assert_eq!(missing(&units, true), missing(&units, false), "bit {bit}");
        }
    }
}

fn compare_damf_metadata(tag: &str, units: &[Vec<u8>], split: bool, sets: usize, frames: u64) {
    compare_damf_paths(tag, units, split, sets, frames, false);
}

fn compare_damf_paths(
    tag: &str,
    units: &[Vec<u8>],
    split: bool,
    sets: usize,
    frames: u64,
    damaged: bool,
) {
    let source = Source::memory(tag, units.concat());
    let dir = std::env::temp_dir().join(format!("oadec-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = dir.join("scene");
    let audio = dir.join("scene.atmos.audio");
    let decode = |metadata_only| {
        let mut remarks = Vec::new();
        let result = api::decode_objects(
            &source,
            &base,
            &api::ObjectOptions {
                metadata_only,
                split,
                ..api::ObjectOptions::default()
            },
            &mut remarks,
        )
        .unwrap_or_else(|e| panic!("{tag}, metadata only {metadata_only}: {e:#}"));
        let api::Objects::TrueHd(result) = result else {
            panic!("expected TrueHD")
        };
        let mut summary = Vec::new();
        result.print_summary(&mut summary).unwrap();
        let summary = String::from_utf8(summary).unwrap();
        let clean = result.findings().unwrap().is_clean();
        let lengths: Vec<u64> = summary
            .lines()
            .filter(|line| line.starts_with("DAMF"))
            .map(|line| {
                line.split_once(": ")
                    .unwrap()
                    .1
                    .split_once(" frames x ")
                    .unwrap()
                    .0
                    .parse()
                    .unwrap()
            })
            .collect();
        let mut output = Vec::new();
        // a decode that stops before the end of the stream is partial
        let mut names = ["scene", "scene.002"];
        if !dir.join("scene.atmos").exists() {
            names = ["scene.partial", "scene.002.partial"];
        }
        for name in names.into_iter().take(lengths.len()) {
            for suffix in ["atmos", "atmos.metadata"] {
                let path = dir.join(format!("{name}.{suffix}"));
                output.push(std::fs::read(&path).unwrap());
                std::fs::remove_file(path).unwrap();
            }
            if !metadata_only {
                std::fs::remove_file(dir.join(format!("{name}.atmos.audio"))).unwrap();
            }
        }
        (lengths, output, clean)
    };
    let full = decode(false);
    assert_eq!(full.0.len(), sets);
    assert_eq!(full.0.iter().sum::<u64>(), frames);
    std::fs::write(&audio, b"existing audio").unwrap();
    let metadata = decode(true);
    assert_eq!(std::fs::read(&audio).unwrap(), b"existing audio");
    if full == metadata {
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    std::fs::remove_file(audio).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(metadata.0, full.0, "{tag}");
    assert!(metadata.1 == full.1, "{tag}: DAMF files differ");
    if damaged {
        assert!(!full.2, "{tag}: expected a damage finding");
        assert!(!metadata.2, "{tag}: metadata must report damage");
    }
}

fn trim_object_unit(units: &[Vec<u8>], at: usize, count: u32) -> Vec<Vec<u8>> {
    let config = StreamConfig::from_major_sync(&first_sync(units)).unwrap();
    let (au, _) = AccessUnit::parse(&units[at], Some(&config)).unwrap();
    let mut segment = units[at][au.segment_range(OBJECTS)].to_vec();
    let tail = segment.len() - usize::from(au.directory[OBJECTS].crc_present) * 2;
    let marker = oadec_truehd::segment::TERMINATOR;
    let word = ((marker << 14) | (1 << 13) | count).to_be_bytes();
    if u32::from_be_bytes(segment[tail - 4..tail].try_into().unwrap()) >> 14 == marker {
        segment[tail - 4..tail].copy_from_slice(&word);
    } else {
        segment.splice(tail..tail, word);
    }
    with_segment(units, at, OBJECTS, &segment)
}

fn break_segment_crc(units: &mut [Vec<u8>], at: usize, substream: usize) {
    let config = StreamConfig::from_major_sync(&first_sync(units)).unwrap();
    let (au, _) = AccessUnit::parse(&units[at], Some(&config)).unwrap();
    assert!(au.directory[substream].crc_present);
    units[at][au.segment_range(substream).end - 1] ^= 1;
}

#[test]
fn metadata_conceals_bad_segments_through_their_next_restart() {
    let units = units_of(&with_objects(BEFORE - 8, 1, 64));
    let trimmed = trim_object_unit(&units, 14, 7);
    let trimmed = trim_object_unit(&trimmed, 15, 7);
    for substream in 0..=OBJECTS {
        let mut damaged = trimmed.clone();
        break_segment_crc(&mut damaged, 12, substream);
        compare_damf_paths(
            &format!("metadata-crc-{substream}"),
            &damaged,
            false,
            1,
            (units.len() * SPA) as u64,
            true,
        );
    }
    let mut damaged = trimmed;
    let (au, _) = AccessUnit::parse(&damaged[8], None).unwrap();
    damaged[8][au.segment_range(OBJECTS).start] ^= 8;
    compare_damf_paths("metadata-bad-restart", &damaged, false, 1, 2560, true);
}

#[test]
fn metadata_judges_the_units_between_two_object_sets() {
    let before = units_of(&with_objects(4, 1, 24));
    let plain = units_of(&made("plain"));
    let after = units_of(&with_objects(2, 51, 24));
    let frames = ((before.len() + after.len()) * SPA) as u64;
    let at = before.len() + plain.len() / 2;
    let mut unread = plain.clone();
    unparse_object_unit(&mut unread, plain.len() / 2);
    let unread = [before.clone(), unread, after.clone()].concat();
    let units = [before, plain, after].concat();
    compare_damf_paths("between-sound", &units, true, 2, frames, false);
    let mut damaged = units;
    *damaged[at].last_mut().unwrap() ^= 1;
    compare_damf_paths("between-crc", &damaged, true, 2, frames, true);
    compare_damf_paths("between-unread", &unread, true, 2, frames, true);
}

#[test]
fn metadata_drops_only_sound_duplicate_units() {
    let units = units_of(&with_objects(BEFORE - 8, 1, 32));
    let mut duplicate = units.clone();
    duplicate.insert(9, units[8].clone());
    compare_damf_metadata("metadata-duplicate", &duplicate, false, 1, 1280);
    break_segment_crc(&mut duplicate, 8, 0);
    break_segment_crc(&mut duplicate, 9, 0);
    compare_damf_paths("metadata-bad-duplicate", &duplicate, false, 1, 1320, true);
}

fn unparse_object_unit(units: &mut [Vec<u8>], at: usize) {
    let (au, _) = AccessUnit::parse(&units[at], None).unwrap_or_else(|_| {
        let config = StreamConfig::from_major_sync(&first_sync(units)).unwrap();
        AccessUnit::parse(&units[at], Some(&config)).unwrap()
    });
    let unit = &mut units[at];
    let dir = au.segments_start - 2 * au.directory.len();
    assert!(au.directory.iter().all(|entry| !entry.extra_word));
    let old = [unit[dir], unit[dir + 1]];
    let new = [old[0] | 0x0f, 0xff];
    unit[dir..dir + 2].copy_from_slice(&new);
    let diff = old[0] ^ old[1] ^ new[0] ^ new[1];
    unit[0] ^= (diff ^ (diff << 4)) & 0xf0;
}

#[test]
fn metadata_keeps_unreadable_units_and_fills_the_next_gap() {
    let units = units_of(&with_objects(BEFORE - 8, 1, 320));
    let mut bad = trim_object_unit(&units, 211, 7);
    unparse_object_unit(&mut bad, 209);
    compare_damf_paths("metadata-unreadable", &bad, false, 1, 12800, true);
    let mut gap = units;
    let hole = 218..224;
    let bytes = gap[hole.clone()].iter().map(Vec::len).sum();
    gap.splice(hole, [vec![0; bytes]]);
    compare_damf_paths("metadata-gap", &gap, false, 1, 12800, true);
    unparse_object_unit(&mut gap, 209);
    compare_damf_paths("metadata-unreadable-gap", &gap, false, 1, 12800, true);
}

#[test]
fn metadata_stops_at_a_major_sync_configuration_change() {
    let object = units_of(&with_objects(BEFORE - 8, 1, 32));
    let plain = units_of(&made("plain"));
    let units = [object, plain].concat();
    compare_damf_paths("metadata-config-stop", &units, false, 1, 1280, true);
}

#[test]
fn metadata_counts_malformed_extra_data() {
    let mut units = units_of(&with_objects(BEFORE - 8, 1, 32));
    let unit = &mut units[17];
    unit.extend([0xe0, 1]); // a word is declared, but its body is missing
    let words = (unit.len() / 2) as u16;
    unit[..2].copy_from_slice(&words.to_be_bytes());
    let units = repaired(&units);
    compare_damf_paths("metadata-bad-extra", &units, false, 1, 1280, true);
}

#[test]
fn metadata_reads_a_terminator_without_a_crc_trailer() {
    let mut model = with_objects(BEFORE - 8, 1, 32);
    model.layout.trailer = false;
    let units = trim_object_unit(&units_of(&model), 31, 7);
    compare_damf_metadata("metadata-no-crc", &units, false, 1, 1273);
}

#[test]
fn metadata_keeps_bounded_replay_past_a_missing_major_sync() {
    let mut model = with_objects(BEFORE - 8, 1, 144);
    model.layout.sync_interval = 128;
    let mut units = units_of(&model);
    units.remove(128);
    let units = trim_object_unit(&units, 142, 7);
    compare_damf_metadata("metadata-replay-after-missing-sync", &units, false, 1, 5713);
}

#[test]
fn metadata_leaves_the_old_set_after_a_read_error() {
    use io::Read;
    let dir =
        std::env::temp_dir().join(format!("oadec-metadata-read-error-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = dir.join("scene");
    let header = dir.join("scene.atmos");
    let metadata = dir.join("scene.atmos.metadata");
    let audio = dir.join("scene.atmos.audio");
    for path in [&header, &metadata, &audio] {
        std::fs::write(path, b"existing").unwrap();
    }
    let bytes = with_objects(BEFORE - 8, 1, 1440).stream().unwrap().bytes;
    let reader = io::Cursor::new(bytes).chain(ReadFailure(dir.clone()));
    let source = Source::once("metadata-read-error", reader).unwrap();
    let error = api::decode_objects(
        &source,
        &base,
        &api::ObjectOptions {
            metadata_only: true,
            warp: Some(api::Warp::None),
            trim_mode: Some(oadec_engine::damf::TrimMode::None),
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .expect_err("the read failed after opening the set");
    assert!(format!("{error:#}").contains("injected read failure"));
    for path in [&header, &metadata, &audio] {
        assert_eq!(std::fs::read(path).unwrap(), b"existing");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    std::fs::remove_dir_all(&dir).unwrap();
}

struct ReadFailure(std::path::PathBuf);

impl io::Read for ReadFailure {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        let there = std::fs::read_dir(&self.0)?.count();
        assert_eq!(there, 3 + 2, "the set was opened, beside the old one");
        Err(io::Error::other("injected read failure"))
    }
}

#[test]
fn metadata_follows_a_restart_in_the_second_block() {
    let (units, at) = restart_in_the_second_block(AFTER);
    compare_damf_metadata("late-restart-stop", &units, false, 1, (at * SPA) as u64);
    compare_damf_metadata(
        "late-restart-split",
        &units,
        true,
        2,
        (units.len() * SPA) as u64,
    );
    let (units, _) = restart_in_the_second_block(BEFORE);
    compare_damf_metadata(
        "late-restart-same",
        &units,
        true,
        1,
        (units.len() * SPA) as u64,
    );
}

#[test]
fn metadata_counts_only_terminators_after_the_last_audio_block() {
    use oadec_truehd::{ParserState, SampleBuffer, Segment, segment::TERMINATOR};

    let stream = with_objects(BEFORE - 8, 1, 32).stream().unwrap();
    let units = units(&stream);
    let config = StreamConfig::from_major_sync(&first_sync(&units)).unwrap();
    let top = OBJECTS;
    let mut false_footer = None;
    for (i, bytes) in units.iter().enumerate().take(units.len() - 1) {
        let (au, _) = AccessUnit::parse(bytes, Some(&config)).unwrap();
        let section = &bytes[au.segment_range(top)];
        let end = section.len() - 2; // parity and CRC
        let word = u32::from_be_bytes(section[end - 4..end].try_into().unwrap());
        let padding = word.trailing_zeros(); // the final-block bit precedes the alignment zeroes
        if padding <= 5 {
            let mut section = section.to_vec();
            let candidate = (TERMINATOR << 14) | (1 << 13) | (1 << padding);
            section[end - 4..end].copy_from_slice(&candidate.to_be_bytes());
            false_footer = Some(with_segment(&units, i, top, &section));
            break;
        }
    }
    let false_footer = false_footer.expect("a last-block bit in the low six bits");
    compare_damf_metadata(
        "false-terminator",
        &false_footer,
        false,
        1,
        (units.len() * SPA) as u64,
    );

    let last = units.len() - 1;
    let (au, _) = AccessUnit::parse(&units[last], Some(&config)).unwrap();
    let mut section = units[last][au.segment_range(top)].to_vec();
    let end = section.len() - 2;
    let word = (TERMINATOR << 14) | (1 << 13) | 7;
    section[end - 4..end].copy_from_slice(&word.to_be_bytes());
    let true_footer = with_segment(&units, last, top, &section);
    let mut state = ParserState::new(&config);
    let mut buffer = SampleBuffer::default();
    for (index, bytes) in true_footer.iter().enumerate() {
        let (au, _) = AccessUnit::parse(bytes, Some(&config)).unwrap();
        let segment = Segment::parse(
            &bytes[au.segment_range(top)],
            &mut state,
            top,
            true,
            &mut buffer,
        )
        .unwrap();
        assert_eq!(
            segment.terminator.map(|t| t.zero_samples),
            (index == last).then_some(7)
        );
    }
    compare_damf_metadata(
        "true-terminator",
        &true_footer,
        false,
        1,
        (units.len() * SPA) as u64 - 7,
    );
}

/// The directory of the unit that changes the channels of the object
/// presentation says that its fourth substream carries no restart header
/// (`restart_nonexistent`), which it does: a decoder reads the segment all
/// the same, and the header in it, and so does its look before the unit.
/// Nothing of the ten channels is written under the header of twelve.
#[test]
fn a_channel_count_change_the_directory_does_not_announce_is_met() {
    let (mut units, at) = twelve_then_ten();
    let (au, _) = AccessUnit::parse(&units[at], None).expect("the unit parses");
    assert!(au.directory.iter().all(|e| !e.extra_word));
    let entry = au.segments_start - 2 * (au.directory.len() - OBJECTS);
    units[at][entry] |= 0x40;
    let units = repaired(&units);
    let (au, _) = AccessUnit::parse(&units[at], None).expect("the unit parses");
    assert!(au.directory[OBJECTS].restart_nonexistent);
    let mut decoder = Decoder::new(&first_sync(&units), OBJECTS).expect("a decoder");
    for (k, unit) in units[..at].iter().enumerate() {
        decoder
            .decode(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
    }
    assert_eq!(
        decoder.channel_change(&units[at]),
        Some(ConfigChange::CHANNEL_COUNT)
    );

    let (told, said, code) = decoded(&units, Some(OBJECTS));
    assert_eq!(code, 7, "{said}");
    assert_eq!(each_unit_under_its_header(&told, &said), at, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} ")),
        "{said}"
    );
    let (sink, _, _) = streamed_of(&units, OBJECTS, LayoutChange::Split);
    sink.each_unit_under_its_shape();
}

/// The restart header that changes the channels of the object
/// presentation reads whole and the block behind it does not: the segment
/// ends with the header. A decode that stops, stops there, where the
/// stream says ten. The substream is read again from its next restart
/// header, eight units on, which says ten channels again; a decode that
/// conceals and splits writes the units of ten channels, when they come,
/// under a shape of ten, and not under the twelve the units of silence
/// between were written under: what the look before that unit holds the
/// header to is the twelve the presentation is decoded with, not the ten
/// the header that failed left with the parser.
#[test]
fn a_channel_count_change_whose_block_fails_is_met_where_it_is_read() {
    let (units, at) = twelve_then_ten();
    let ten = with_objects(AFTER - 8, 101, 16)
        .stream()
        .expect("the stream writes");
    let first = ten
        .blocks
        .iter()
        .find(|b| b.unit == 0 && b.substream == 3)
        .expect("a block");
    let (_, end) = first.restart.expect("a restart header");
    let bits = bits_of(&ten.bytes, first.segment.0 * 8, end);
    let (au, _) = AccessUnit::parse(&units[at], None).expect("the unit parses");
    let trailer = if au.directory[OBJECTS].crc_present {
        2
    } else {
        0
    };
    let units = with_segment(&units, at, OBJECTS, &packed(&bits, trailer));

    let (sink, changes, _) = streamed_of(&units, OBJECTS, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    assert!(
        changes.iter().any(|(_, what, new)| what
            == ConfigChange::CHANNEL_COUNT
            && *new == Some(AFTER as u16)),
        "{changes:?}"
    );
    let (told, said, code) = decoded(&units, Some(OBJECTS));
    assert_eq!(code, 7, "{said}");
    assert_eq!(each_unit_under_its_header(&told, &said), at, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} ")),
        "{said}"
    );

    let again = at + 8;
    let mut decoder = Decoder::new(&first_sync(&units), OBJECTS).expect("a decoder");
    decoder.on_config_change(OnConfigChange::Continue);
    for (k, unit) in units[..again].iter().enumerate() {
        let (d, _) = decoder
            .decode_concealing(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
        assert_eq!(d.channels, BEFORE, "unit {k}");
    }
    assert_eq!(
        decoder.channel_change(&units[again]),
        Some(ConfigChange::CHANNEL_COUNT)
    );
}

/// [`plainly`]'s stream of six channels, `units` long, whose major syncs
/// assign the six otherwise from unit `at` on ([`SIX_FIRST`], then
/// [`SIX_THEN`]), as many of them, under one configuration.
fn six_assigned_otherwise_at(at: usize, units: usize) -> Vec<Vec<u8>> {
    let mut six = units_of(&plainly(2, &[1, 2, 3, 4, 5, 6], units));
    for unit in &mut six[at..] {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            put_bits(unit, SIX_ASSIGNMENT_BIT, 5, SIX_THEN);
        }
    }
    let six = repaired(&six);
    assert_eq!(
        u32::from(first_sync(&six).format_info.sixch_channel_assignment),
        SIX_FIRST
    );
    six
}

/// What a decoder of presentation `p` of `units` that follows changes and
/// conceals names: each unit that carries a change, and what changed; and
/// the units whose fault it concealed.
fn named_by_a_decoder_that_follows(
    units: &[Vec<u8>],
    p: usize,
) -> (Vec<(usize, &'static str)>, Vec<usize>) {
    let mut decoder = Decoder::new(&first_sync(units), p).expect("a decoder");
    decoder.on_config_change(OnConfigChange::Continue);
    let mut named = Vec::new();
    let mut concealed = Vec::new();
    for (k, unit) in units.iter().enumerate() {
        let following = decoder
            .decode_following(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
        if following.fault.is_some() {
            concealed.push(k);
        }
        if let Some(change) = following.change {
            named.push((k, change.what));
        }
    }
    (named, concealed)
}

/// The six-channel assignment changes at unit `at` of `units` (K10), and
/// `sound` is the same stream undamaged: a decoder that follows names the
/// change at that unit, and a decode that splits writes every unit from it
/// on under the shape a decode of `sound` writes it under.
fn followed_as_where_sound(units: &[Vec<u8>], sound: &[Vec<u8>], at: usize) {
    let (sink, changes, _) = streamed_of(units, 1, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    let told: Vec<(u64, &str)> = changes.iter().map(|(u, w, _)| (*u, w.as_str())).collect();
    assert_eq!(told, [(at as u64, ConfigChange::CHANNEL_ASSIGNMENT)]);
    let (whole, _, _) = streamed_of(sound, 1, LayoutChange::Split);
    for unit in at as u64..units.len() as u64 {
        assert_eq!(sink.shape_of(unit), whole.shape_of(unit), "unit {unit}");
    }
}

/// The six-channel assignment changes at unit 8 under one configuration,
/// and nothing of the six-channel presentation was decoded before it: the
/// segment of its substream in unit 0 does not parse, and the presentation
/// is silent until the restart header of unit 8. A decoder that follows
/// names the change there all the same, and a decode that splits writes the
/// units from it on under the shape of the new assignment, as it does where
/// unit 0 is sound. The change used to be lost: the major sync that carried
/// it was in force, and no later one changed anything (round 8, K10; WP3b
/// review F1).
#[test]
fn an_assignment_change_is_named_where_nothing_was_decoded_before_it() {
    let at = 8;
    let sound = six_assigned_otherwise_at(at, 24);
    let (au, _) = AccessUnit::parse(&sound[0], None).expect("the unit parses");
    let zeros = vec![0; au.segment_range(1).len()];
    let units = with_segment(&sound, 0, 1, &zeros);
    let (named, concealed) = named_by_a_decoder_that_follows(&units, 1);
    assert_eq!(concealed.first(), Some(&0), "unit 0 is not read");
    assert_eq!(named, [(at, ConfigChange::CHANNEL_ASSIGNMENT)]);
    followed_as_where_sound(&units, &sound, at);
}

/// The six-channel assignment changes at unit 8, whose segment of the
/// six-channel substream fails its check: the unit is concealed, and the
/// change it carries is named there all the same, the units from it on
/// written under the shape of the new assignment (WP3b review F1, the case
/// of it a parsed unit can reach).
#[test]
fn an_assignment_change_in_a_unit_concealed_is_named_there() {
    let at = 8;
    let sound = six_assigned_otherwise_at(at, 24);
    let mut units = sound.clone();
    let (au, _) = AccessUnit::parse(&units[at], None).expect("the unit parses");
    let range = au.segment_range(1);
    units[at][range.start + range.len() / 2] ^= 0x10;
    let (named, concealed) = named_by_a_decoder_that_follows(&units, 1);
    assert_eq!(concealed.first(), Some(&at), "unit {at} is concealed");
    assert_eq!(named, [(at, ConfigChange::CHANNEL_ASSIGNMENT)]);
    followed_as_where_sound(&units, &sound, at);
}

/// The restart header that changes the channels of the object presentation
/// is in the second block of its segment ([`ten_in_the_second_block`]): a
/// decode that stops refuses the unit once its decoding meets the header,
/// and counts nothing of it -- the lossless check its restart header closes,
/// its input timing, nothing -- as it counts nothing of a unit it refuses
/// before decoding it (WP3b review F2). A pass of every presentation keeps
/// the same counters for the one it stops.
#[test]
fn a_unit_refused_once_decoded_is_not_counted() {
    let (units, at) = ten_in_the_second_block();
    let mut decoder = Decoder::new(&first_sync(&units), OBJECTS).expect("a decoder");
    for (k, unit) in units[..at].iter().enumerate() {
        decoder
            .decode(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
    }
    let before = format!("{:?}", decoder.stats());
    let refused = decoder.decode(&units[at]).map(|d| d.channels);
    assert!(
        matches!(refused, Err(Error::ConfigChanged { what }) if what == ConfigChange::CHANNEL_COUNT),
        "{refused:?}"
    );
    assert_eq!(format!("{:?}", decoder.stats()), before);

    let mut multi =
        MultiDecoder::new(&first_sync(&units), &presentations(&units)).expect("a decoder");
    for (k, unit) in units.iter().enumerate() {
        multi
            .decode_concealing(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
    }
    assert_eq!(
        format!("{:?}", multi.stats(OBJECTS).expect("selected")),
        before
    );
}

/// `verify` names the count change a restart header makes in the unit after
/// a major sync that repeats a change of configuration. The six channels are
/// assigned otherwise from unit 8 on, which `verify` names a change of the
/// first major sync's format, at unit 8 and again at unit 16; the segment of
/// the fourth substream in unit 16 carries no restart header, and the
/// restart header in unit 17 says that the object presentation went from
/// twelve channels to ten. The count it is held to is the one before unit
/// 16, which brought no other configuration; it used to be forgotten there
/// (WP3b review F3).
#[test]
fn a_count_change_after_a_repeated_change_of_configuration_is_named() {
    let at = 8;
    let twelve = with_objects(BEFORE - 8, 1, 32)
        .stream()
        .expect("the stream writes");
    let ten = with_objects(AFTER - 8, 101, 32)
        .stream()
        .expect("the stream writes");
    let restarts = |stream: &Stream, k: usize| {
        stream
            .blocks
            .iter()
            .any(|b| b.unit == k && b.substream == OBJECTS && b.restart.is_some())
    };
    let (quiet, changing) = (2 * at, 2 * at + 1);
    assert!(!restarts(&twelve, changing) && restarts(&ten, quiet));
    let ten = units(&ten);
    let mut twelve = units(&twelve);
    for unit in &mut twelve[at..] {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            put_bits(unit, SIX_ASSIGNMENT_BIT, 5, SIX_THEN);
        }
    }
    let twelve = repaired(&twelve);
    assert_ne!(
        u32::from(first_sync(&twelve).format_info.sixch_channel_assignment),
        SIX_THEN
    );
    let config = StreamConfig::from_major_sync(&first_sync(&twelve)).expect("a configuration");
    let parsed = |unit: &[u8]| {
        AccessUnit::parse(unit, Some(&config))
            .expect("the unit parses")
            .0
    };
    let segment =
        |units: &[Vec<u8>], k: usize| units[k][parsed(&units[k]).segment_range(OBJECTS)].to_vec();
    // unit 16 takes the segment of unit 17, without a restart header, and
    // unit 17 the segment of the first unit of ten channels, with one
    let units = with_segment(&twelve, quiet, OBJECTS, &segment(&twelve, changing));
    let mut units = with_segment(&units, changing, OBJECTS, &segment(&ten, quiet));
    for (k, says) in [(quiet, true), (changing, false)] {
        let au = parsed(&units[k]);
        let entry = au.segments_start - 2 * (au.directory.len() - OBJECTS);
        if says {
            units[k][entry] |= 0x40;
        } else {
            units[k][entry] &= !0x40;
        }
    }
    let units = repaired(&units);
    assert!(parsed(&units[quiet]).directory[OBJECTS].restart_nonexistent);
    assert!(!parsed(&units[changing]).directory[OBJECTS].restart_nonexistent);

    let scan = scan::scan_with(&Source::memory("repeated", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    let named: Vec<(Option<u64>, bool)> = changed
        .listed
        .iter()
        .map(|f| (f.at.unit, f.message.contains("the channel count changes")))
        .collect();
    assert!(
        named.contains(&(Some(at as u64), false))
            && named.contains(&(Some(quiet as u64), false))
            && named.contains(&(Some(changing as u64), true)),
        "{changed:?}"
    );
}

/// The labels of the channels a decode that follows changes writes of
/// presentation `p` of `units`, in the order it writes them, unit by unit.
fn labels_written(units: &[Vec<u8>], p: usize) -> Vec<Vec<String>> {
    use oadec_engine::decode::{OnError, Order, Session};
    let config = StreamConfig::from_major_sync(&first_sync(units)).expect("a configuration");
    let mut session = Session::new(p, false, Order::Interchange);
    session.follow_changes();
    session.on_error(OnError::Conceal);
    let mut offset = 0;
    let mut labels = Vec::new();
    for (k, bytes) in units.iter().enumerate() {
        let has_major_sync =
            AccessUnit::parse(bytes, Some(&config)).is_ok_and(|(au, _)| au.major_sync.is_some());
        let unit = oadec_truehd::Unit {
            offset,
            bytes: bytes.clone(),
            has_major_sync,
            resynced: false,
            gap_before: None,
        };
        let written = session
            .decode(&unit, &mut io::sink())
            .unwrap_or_else(|e| panic!("unit {k}: {e}"))
            .is_some();
        if written {
            labels.push(session.output_labels());
        }
        offset += bytes.len() as u64;
    }
    labels
}

/// What a decode that follows changes writes of the object presentation of
/// `units`, `first` before unit `at` and `then` from it on: each unit before
/// it labelled and ordered as a decode of `first` alone, each from it on as
/// one of `then` alone, and the two otherwise (WP3b review F4).
fn relabelled_at(units: &[Vec<u8>], first: &Made, then: &Made, at: usize) {
    let before = labels_written(&units_of(first)[..1], OBJECTS).remove(0);
    let after = labels_written(&units_of(then)[..1], OBJECTS).remove(0);
    assert_ne!(before, after);
    let written = labels_written(units, OBJECTS);
    assert_eq!(written.len(), units.len());
    for (k, labels) in written.iter().enumerate() {
        let expected = if k < at { &before } else { &after };
        assert_eq!(labels, expected, "unit {k}");
    }
}

/// The object presentation of sixteen channels in four substreams, 2 + 4 +
/// 2 + 8, as [`with_objects`] writes it, whose channels are the
/// intermediate spatial format `isf` (`16ch_intermediate_spatial_format`)
/// and dynamic objects after it.
fn objects_in_isf(isf: u8, units: usize) -> Made {
    let mut made = with_objects(8, 1, units);
    let channels = sixteen_channel_isf(isf)
        .expect("a format of the description")
        .labels()
        .len();
    let sixteen = made
        .layout
        .sixteen
        .as_mut()
        .expect("the 16-channel presentation");
    sixteen.content_description = 0b110;
    sixteen.isf = isf;
    sixteen.dynamic_object_count = (16 - channels - 1) as u8;
    made
}

/// The intermediate spatial format the major sync declares for the object
/// presentation changes at unit 16, its channels as many: SR7.3.0.0 and six
/// objects, then SR9.5.0.0 and two (TrueHD description section 4.4, table
/// 19). What the channels are is what the major sync says, as for the bed:
/// a decode that stops stops there, one that splits labels and orders the
/// units from it on as the new format, and `verify` names the change.
#[test]
fn a_change_of_the_intermediate_spatial_format_is_a_change_of_the_assignment() {
    let at = 16;
    let first = objects_in_isf(2, 32);
    let then = objects_in_isf(3, 32);
    let units = spliced_at(&first, &then, at);
    assignment_changed_at(&units, OBJECTS, at);
    relabelled_at(&units, &first, &then, at);
    let scan = scan::scan_with(&Source::memory("isf", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!((changed.count, changed.first.at.unit), (1, Some(at as u64)));
}

/// Two DVD-Audio assignments of as many channels, four, two of them in
/// group 1: L, R, Lb, Rb (3), and L, R, C, LFE (10).
const FBB_FOUR_FIRST: u32 = 3;
const FBB_FOUR_THEN: u32 = 10;

/// The DVD-Audio assignment of a stream changes at unit 8 to another of as
/// many channels: what the channels are is what the major sync says, not
/// how many it says there are, and the change is one of the assignment. A
/// decode to a file stops there, one that splits tells the change there and
/// writes every unit under its shape, and `verify` names it (WP3b review
/// F4). `oadec-synth` writes the syntax with one substream of one or two
/// channels only, so the stream carries two channels under assignments of
/// four, as [`a_change_of_the_assignment_of_a_dvd_audio_stream_is_a_change_of_it`]
/// carries two under one of one; the two assignments label those two alike,
/// and the masks are not compared.
#[test]
fn a_dvd_audio_assignment_of_as_many_channels_read_otherwise_is_a_change_of_it() {
    let at = 8;
    let mut units = units_of(&made("mlp-plain"));
    for (k, unit) in units.iter_mut().enumerate() {
        if AccessUnit::parse(unit, None).is_ok_and(|(au, _)| au.major_sync.is_some()) {
            let code = if k < at {
                FBB_FOUR_FIRST
            } else {
                FBB_FOUR_THEN
            };
            put_bits(unit, FBB_ASSIGNMENT_BIT, 5, code);
        }
    }
    let units = repaired(&units);
    let assignments: Vec<(usize, u32)> = units
        .iter()
        .enumerate()
        .filter_map(|(k, unit)| {
            let ms = AccessUnit::parse(unit, None).ok()?.0.major_sync?;
            Some((k, u32::from(ms.fbb?.channel_assignment)))
        })
        .collect();
    assert_eq!(
        assignments,
        [(0, FBB_FOUR_FIRST), (8, FBB_FOUR_THEN), (16, FBB_FOUR_THEN)],
        "the major syncs"
    );
    let first = ChannelLabel::mlp_assignment(FBB_FOUR_FIRST as u8);
    let then = ChannelLabel::mlp_assignment(FBB_FOUR_THEN as u8);
    assert_eq!((first.len(), then.len()), (4, 4));
    assert_ne!(first, then);

    let (told, said, code) = decoded(&units, Some(0));
    assert_eq!(code, 7, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {at} "))
            && said.contains(ConfigChange::CHANNEL_ASSIGNMENT),
        "{said}"
    );
    assert_eq!(each_unit_under_its_header(&told, &said), at, "{said}");
    let (sink, changes, code) = streamed_of(&units, 0, LayoutChange::Split);
    sink.each_unit_under_its_shape();
    let told: Vec<(u64, &str)> = changes.iter().map(|(u, w, _)| (*u, w.as_str())).collect();
    assert_eq!(told, [(at as u64, ConfigChange::CHANNEL_ASSIGNMENT)]);
    assert_eq!(code, 0);
    let scan = scan::scan_with(&Source::memory("fbb4", units.concat()), 0).expect("scanned");
    let changed = scan
        .diag
        .tally
        .get(RuleId::ConfigChanged)
        .expect("config.changed");
    assert_eq!((changed.count, changed.first.at.unit), (1, Some(at as u64)));
}

/// What one pass of every presentation that conceals makes of a change of
/// the channels of presentation `p` at unit `at` that stops it, `what`
/// changed: from that unit on `p`, and a presentation that is a copy of it,
/// has no samples and
/// [`MultiDecoded::stopped`](oadec_truehd::MultiDecoded::stopped) names the
/// change, unit after unit; every other presentation has its samples to the
/// end and is never stopped; and the counters of each stopped are those a
/// decoder of it alone keeps.
fn one_pass_stops_alone_at(units: &[Vec<u8>], p: usize, at: usize, what: &str) {
    let all = presentations(units);
    let config = StreamConfig::from_major_sync(&first_sync(units)).expect("a configuration");
    let stopping: Vec<usize> = all
        .iter()
        .copied()
        .filter(|&q| q == p || config.presentations.kind(q) == PresentationKind::CopyOf(p))
        .collect();
    assert!(
        stopping.contains(&p) && stopping.len() < all.len(),
        "{all:?}"
    );
    let mut multi = MultiDecoder::new(&first_sync(units), &all).expect("a decoder");
    for (k, unit) in units.iter().enumerate() {
        let d = multi
            .decode_concealing(unit)
            .unwrap_or_else(|e| panic!("unit {k}: {e}"));
        for &q in &all {
            if stopping.contains(&q) && k >= at {
                assert!(d.presentation(q).is_none(), "unit {k}: samples of {q}");
                assert!(
                    matches!(d.stopped(q), Some(Error::ConfigChanged { what: w }) if *w == what),
                    "unit {k}, presentation {q}: {:?}",
                    d.stopped(q)
                );
            } else {
                assert!(d.stopped(q).is_none(), "unit {k}: {q} stopped");
                assert!(
                    matches!(d.presentation(q), Some(PresentationOut::Available { .. })),
                    "unit {k}, presentation {q}"
                );
            }
        }
    }
    for &q in &stopping {
        let mut alone = Decoder::new(&first_sync(units), q).expect("a decoder");
        for (k, unit) in units[..at].iter().enumerate() {
            alone
                .decode_concealing(unit)
                .unwrap_or_else(|e| panic!("unit {k}: {e}"));
        }
        let refused = alone.decode_concealing(&units[at]).map(|(d, _)| d.channels);
        assert!(
            matches!(refused, Err(Error::ConfigChanged { what: w }) if w == what),
            "presentation {q}: {refused:?}"
        );
        assert_eq!(
            format!("{:?}", multi.stats(q).expect("selected")),
            format!("{:?}", alone.stats()),
            "presentation {q}"
        );
    }
}

/// `MultiDecoder::decode_concealing`, the pass `decode -p all` and
/// `verify --decode` make, stops the presentation whose channels change
/// alone, whether the look before the unit sees the change (a restart
/// header in the first block, a major sync's assignment) or only the
/// decoding does (one in the second block), and says why at that unit and
/// every unit after it (WP3b review F4).
#[test]
fn one_pass_that_conceals_stops_a_presentation_alone_and_says_why() {
    let (units, at) = twelve_then_ten();
    one_pass_stops_alone_at(&units, OBJECTS, at, ConfigChange::CHANNEL_COUNT);
    let (units, at) = ten_in_the_second_block();
    one_pass_stops_alone_at(&units, OBJECTS, at, ConfigChange::CHANNEL_COUNT);
    let at = 8;
    one_pass_stops_alone_at(
        &six_assigned_otherwise_at(at, 24),
        1,
        at,
        ConfigChange::CHANNEL_ASSIGNMENT,
    );
}

/// A stream whose first unit states an output time before its own input
/// time, as damage may leave it: the model of the decoder buffer began its
/// clock at nought, found no place for such a time and looked for one without
/// end, in `info`, in `verify` and in every decode. It is placed before the
/// input, where a later unit of a stream has it, and is no delay.
#[test]
fn an_output_time_before_the_first_input_ends_no_scan() {
    for (input, output) in [(10u16, 60_000u16), (0, 32_769), (32_766, 65_535)] {
        let mut units = units_of(&made("plain"));
        let (au, _) = AccessUnit::parse(&units[0], None).expect("the first unit parses");
        for i in 0..au.directory.len() {
            // two flags and the fourteen bits of the restart sync word, then
            // the output time
            let at = au.segment_range(i).start + 2;
            units[0][at..at + 2].copy_from_slice(&output.to_be_bytes());
        }
        units[0][2..4].copy_from_slice(&input.to_be_bytes());
        let units = repaired(&units);
        let scan =
            scan::scan_keeping(&Source::memory("early", units.concat()), 0, true).expect("scanned");
        let first = scan.layouts.as_ref().expect("the layouts are kept")[0];
        assert_eq!(first.input_timing, input);
        assert_eq!(first.output_timing[0], Some(output));
        assert_eq!(scan.units, units.len() as u64, "{input}, {output}");
    }
}

/// `units` units, in blocks of `sizes`, whose widest presentation is of a
/// square wave for each of `peaks`, as loud as that says, and as `end` says in
/// the last four units: an MLP stream of one substream up to two channels, the
/// object presentation of four over it. The top substream protects its blocks,
/// as [`objects_in_two_blocks`] does.
fn squares(peaks: &[i32], end: Option<i32>, sizes: &[usize], units: usize) -> Stream {
    let protection = Some(Protection {
        counted_beyond_the_data: 0,
        check: Check::HeaderCrc,
    });
    let plain = |n: usize| UnitPlan::uniform(sizes, &vec![Coding::default(); n]);
    let mut made = if peaks.len() <= 2 {
        let mut layout = Layout::new(Family::Mlp, 48_000, peaks.len());
        layout.protection = protection;
        Made {
            layout,
            plans: vec![plain(peaks.len()); units],
            pcm: Vec::new(),
        }
    } else if peaks.len() <= 8 {
        let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
        let above = [peaks.len().min(6) - 2, peaks.len().saturating_sub(6)];
        layout.above = above
            .into_iter()
            .filter(|&n| n > 0)
            .map(Above::new)
            .collect();
        layout.above.last_mut().expect("a substream").protection = protection;
        let plan = layout.above.iter().map(|above| plain(above.channels));
        Made {
            plans: vec![plan.fold(plain(2), UnitPlan::over); units],
            layout,
            pcm: Vec::new(),
        }
    } else {
        let objects = peaks.len() - 8;
        let mut made = with_objects(objects, 1, units);
        made.layout.above[2].protection = protection;
        let plan = plain(2).over(plain(4)).over(plain(2)).over(plain(objects));
        made.plans = vec![plan; units];
        made
    };
    let wave = |&peak: &i32| {
        let of = |n: usize| match end {
            Some(end) if n >= (units - 4) * SPA => end,
            _ => peak,
        };
        (0..units * SPA)
            .map(|n| if n % 2 == 0 { of(n) } else { -of(n) })
            .collect()
    };
    made.pcm = peaks.iter().map(wave).collect();
    made.stream().expect("the stream writes")
}

/// The units of `streams`, one after the other. The first unit of the last is
/// put together: block `k` of its top substream is the first block of the
/// first unit of `within[k]`, with the restart header that opens it.
fn restarted_within(streams: &[&Stream], within: &[&Stream]) -> Vec<Vec<u8>> {
    let (last, before) = streams.split_last().expect("a stream");
    let at: usize = before.iter().map(|s| s.unit_offsets.len()).sum();
    let top = |stream: &Stream| {
        let of = |s: &&oadec_synth::BlockSpans| s.unit == 0;
        let top = stream.blocks.iter().filter(of).map(|s| s.substream).max();
        top.expect("a block")
    };
    let mut bits = Vec::new();
    for (k, stream) in within.iter().enumerate() {
        let (from, to) = block_bits(stream, 0, top(stream), 0);
        bits.extend(bits_of(&stream.bytes, from, to));
        bits.push(k + 1 == within.len());
    }
    let s = top(last);
    let own: Vec<_> = last
        .blocks
        .iter()
        .filter(|b| (b.unit, b.substream) == (0, s))
        .collect();
    let end = block_bits(last, 0, s, own.len() - 1).1;
    let trailer = own[0].segment.1 - (end + 1).div_ceil(16) * 2;
    let all: Vec<_> = streams.iter().flat_map(|stream| units(stream)).collect();
    with_segment(&all, at, s, &packed(&bits, trailer))
}

/// Streams whose widest presentation changes its channels, between units and
/// within one, by name, and the presentation: the channels that go, or that
/// have not come yet, are the loud ones, from channel `loud` on. `quiet`
/// units follow, and four of a loud passage, before which one is lost.
fn changing_channels(quiet: usize) -> Vec<(String, usize, Vec<Vec<u8>>)> {
    const LOW: i32 = 10;
    let mut all = Vec::new();
    for (p, wide, narrow, loud) in [
        (0, 2, 1, 1),
        (1, 6, 5, 5),
        (3, 12, 10, 10),
        (3, 16, 9, 12),
        (3, 16, 12, 12),
    ] {
        let halves = [SPA / 2, SPA / 2];
        let end = |n: usize| squares(&vec![LOW; n], Some(50_000), &halves, quiet + 5);
        let low = |n: usize, first: usize| squares(&vec![LOW; n], None, &[first, SPA - first], 8);
        let peaks: Vec<_> = (0..wide)
            .map(|ch| if ch < loud { LOW } else { 400_000 })
            .collect();
        let w = squares(&peaks, None, &halves, 8);
        let (n, still) = (end(narrow), end(wide));
        let (first, third) = (low(wide, 12), low(narrow, 8));
        let cases: [(&str, &[&Stream], &[&Stream]); 6] = [
            ("narrower", &[&w, &n], &[&n, &n]),
            ("narrower-within-the-first", &[&n], &[&w, &n]),
            ("narrower-within", &[&w, &n], &[&w, &n]),
            ("wider", &[&w, &n, &still], &[&still, &still]),
            ("wider-within", &[&w, &still], &[&n, &still]),
            (
                "narrower-and-back-within",
                &[&w, &still],
                &[&first, &third, &still],
            ),
        ];
        for (name, streams, within) in cases {
            let mut units = restarted_within(streams, within);
            units.remove(units.len() - 5);
            all.push((
                format!("{wide}-{narrow}-{loud}-{name}"),
                p,
                repaired(&units),
            ));
        }
    }
    all
}

/// The peaks a unit is lent with are what a walk over its samples finds, in
/// every channel: also where the channels of the presentation change, between
/// units or within one, and rows hold samples of units before, which the
/// decoder read itself or took from a section. A unit without is one that
/// becomes wider within, and no other.
#[test]
fn the_peaks_of_a_unit_are_those_of_its_rows_where_the_channels_change() {
    let (mut given, mut taken) = (0, 0);
    let both = |policy| [(policy, false), (policy, true)];
    let ways = [OnConfigChange::Continue, OnConfigChange::Stop].map(both);
    for (name, p, units) in changing_channels(3) {
        let sync = first_sync(&units);
        let sync_word = units[0][4..8].to_vec();
        let of = |bytes: &Vec<u8>| oadec_truehd::Unit {
            offset: 0,
            bytes: bytes.clone(),
            has_major_sync: bytes[4..8] == sync_word,
            resynced: false,
            gap_before: None,
        };
        let framed: Vec<_> = units.iter().map(of).collect();
        for (policy, sections) in ways.into_iter().flatten() {
            let mut decoder = Decoder::new(&sync, p).expect("a decoder");
            decoder.on_config_change(policy);
            for (k, unit) in units.iter().enumerate() {
                if sections && framed[k].has_major_sync && decoder.wants_section() {
                    let next = (k + 1..units.len()).find(|&e| framed[e].has_major_sync);
                    let run = &framed[k..next.unwrap_or(units.len())];
                    if let Some(section) = Section::decode(run.into(), p, None) {
                        decoder.give(section);
                        taken += run.len();
                    }
                }
                let Ok((decoded, fault)) = decoder.decode_concealing(unit) else {
                    assert_eq!(policy, OnConfigChange::Stop, "{name}, unit {k}");
                    break;
                };
                assert!(fault.is_none(), "{name}, unit {k}: {fault:?}");
                // the first unit after the eight of the wide stream
                let widens = k == 8
                    && ["wider-within", "and-back-within"]
                        .iter()
                        .any(|n| name.ends_with(n));
                assert!(
                    sections || widens == decoded.peaks.is_none(),
                    "{name}, unit {k}"
                );
                let Some(peaks) = decoded.peaks else { continue };
                given += 1;
                let most = |ch: usize| decoded.pcm.iter().map(|row| row[ch].unsigned_abs()).max();
                let walked: Vec<_> = (0..decoded.channels)
                    .map(|ch| most(ch).unwrap() as f32)
                    .collect();
                assert_eq!(
                    peaks[..decoded.channels],
                    walked,
                    "{name}, {policy:?}, {sections}, unit {k}"
                );
            }
        }
    }
    assert!(
        given > 200 && taken > 200,
        "{given} units with peaks, {taken} in sections"
    );
}

/// The samples of a streamed decode, and what it said of them.
#[derive(Default)]
struct Samples {
    events: Vec<StreamEvent>,
    bytes: Vec<u8>,
}

impl StreamSink for Samples {
    fn event(&mut self, event: &StreamEvent) -> SinkResult {
        self.events.push(event.clone());
        Ok(())
    }

    fn pcm(&mut self, frame: PcmFrame<'_>) -> SinkResult {
        self.bytes.extend_from_slice(frame.bytes);
        Ok(())
    }
}

/// A burst after a loss is held to the channels there are: how loud a channel
/// was that has gone since says nothing of it, whatever the memory the
/// samples are read into still holds. The burst goes silent, and samples and
/// report are the same on every number of threads, each time.
#[test]
fn a_channel_that_went_holds_no_burst_up() {
    // the threads read runs of 128 units and up to the next major sync
    const RUN: usize = 136;
    const BURST: i32 = 50_000;
    let halves = [SPA / 2, SPA / 2];
    let low = |channels: usize, units| squares(&vec![10; channels], None, &halves, units);
    let loud = squares(&[10, 10, 10, 10, 10, 400_000], None, &halves, 4 * RUN);
    // the last four units are the burst, and the one before them is lost
    let lossy = |quiet: usize| {
        let mut all = units(&squares(&[10; 5], Some(BURST), &halves, quiet + 5));
        all.remove(quiet);
        all
    };
    let (still, after) = (units(&low(6, 2 * RUN)), units(&low(5, 20 * RUN)));
    let loud = units(&loud);
    for (name, parts, behind) in [
        (
            "six loud, six low, five",
            [loud.clone(), still, lossy(44 * RUN)],
            0,
        ),
        (
            "six loud, five, five",
            [loud, lossy(20 * RUN + 1), after],
            20 * RUN,
        ),
    ] {
        let stream = repaired(&parts.concat()).concat();
        let heard = |threads: usize| {
            let mut options = StreamOptions::new("stream");
            options.pcm.presentation = Some(1);
            options.pcm.threads = Some(threads);
            options.on_layout_change = Some(LayoutChange::Split);
            let mut sink = Samples::default();
            let input = Box::new(io::Cursor::new(stream.clone()));
            let end = decode_reader(input, options, &mut sink).expect("decoded");
            let mut said = Vec::new();
            end.print_summary(&mut io::sink(), &mut said).expect("said");
            end.report_findings(&mut said).expect("said");
            let said = String::from_utf8(said).expect("text");
            let timeless = said.lines().filter(|line| !line.starts_with("speed: "));
            (sink, timeless.collect::<Vec<_>>().join("\n"))
        };
        let (alone, said) = heard(1);
        // the burst falls within a fade, and is not heard after it
        let end = alone.bytes.len() - behind * SPA * 5 * 3;
        let burst = &alone.bytes[end - SPA * 5 * 3..end];
        assert!(burst.iter().all(|&b| b == 0), "{name}");
        assert!(said.contains("5 channels muted"), "{name}: {said}");
        for threads in [2, 2, 2, 3, 3, 3, 4, 4, 8, 8] {
            let (sink, told) = heard(threads);
            assert!(sink.bytes == alone.bytes, "{name}, {threads} threads");
            assert_eq!(sink.events, alone.events, "{name}, {threads} threads");
            assert_eq!(told, said, "{name}, {threads} threads");
        }
    }
}
