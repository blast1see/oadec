//! Every rule on a small master made here: sound as it is, and with the one
//! fault the rule is for.

use std::io::Cursor;

use super::*;

const RATE: u32 = 48_000;
const FRAMES: u64 = 4000;

const HEADER: &str = "\
version: 0.5.1
presentations:
  - type: home
    simplified: false
    metadata: s.atmos.metadata
    audio: s.atmos.audio
    offset: 0
    fps: 24
    bedInstances:
      - channels:
          - channel: L
            ID: 0
          - channel: R
            ID: 1
          - channel: C
            ID: 2
          - channel: LFE
            ID: 3
          - channel: Lss
            ID: 4
          - channel: Rss
            ID: 5
          - channel: Lrs
            ID: 6
          - channel: Rrs
            ID: 7
          - channel: Lts
            ID: 8
          - channel: Rts
            ID: 9
    objects:
      - ID: 10
      - ID: 11
";

const METADATA: &str = "\
sampleRate: 48000
events:
  - ID: 0
    samplePos: 0
    active: true
  - ID: 10
    samplePos: 0
    active: true
    pos: [-1, 1, 0]
    gain: 0
  - ID: 11
    samplePos: 0
    active: true
    pos: [1, 1, 0]
  - ID: 10
    samplePos: 1000
    pos: [0, 1, 0]
  - ID: 10
    samplePos: 2000
    pos: [0, 0, 0]
";

/// A CAF file whose format says `flags`, `bits` and `channels`, with a `data`
/// chunk that says `size` and holds `samples`.
fn caf_of(rate: f64, flags: u32, bits: u32, channels: u32, size: i64, samples: &[u8]) -> Vec<u8> {
    let mut out = b"caff\0\x01\0\0desc\0\0\0\0\0\0\0\x20".to_vec();
    out.extend(rate.to_be_bytes());
    out.extend(b"lpcm");
    for word in [flags, channels * bits / 8, 1, channels, bits] {
        out.extend(word.to_be_bytes());
    }
    out.extend(b"data");
    out.extend(size.to_be_bytes());
    out.extend([0; 4]);
    out.extend(samples);
    out
}

/// The audio of the set: silence in `channels` columns.
fn caf(channels: u32) -> Vec<u8> {
    let samples = vec![0; FRAMES as usize * channels as usize * 3];
    let size = samples.len() as i64 + 4;
    caf_of(f64::from(RATE), 0, 24, channels, size, &samples)
}

fn damf(header: &str, metadata: &str, audio: &[u8]) -> Report {
    check_damf(
        header.as_bytes(),
        Cursor::new(metadata),
        Some(Cursor::new(audio)),
    )
    .unwrap()
}

/// The rules with a finding, by name, and how many each has.
fn found(report: &Report) -> Vec<(&'static str, u64)> {
    report.counts().iter().map(|(r, n)| (r.id(), *n)).collect()
}

fn line(text: &str) -> String {
    format!("{text}\n")
}

/// `text` with `from`, which it has once, made `to`.
fn with(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "{from}");
    text.replace(from, to)
}

/// The one finding of an event file that differs from the sound one so.
fn metadata(from: &str, to: &str) -> Report {
    damf(HEADER, &with(METADATA, from, to), &caf(12))
}

fn header(from: &str, to: &str) -> Report {
    damf(&with(HEADER, from, to), METADATA, &caf(12))
}

fn refused(result: Result<Report, CheckError>) -> String {
    match result {
        Err(CheckError::Unsupported(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_sound_set_has_no_finding_and_says_what_it_holds() {
    let report = damf(HEADER, METADATA, &caf(12));
    assert_eq!(report.listed(), []);
    assert_eq!(
        (report.sample_rate, report.channels, report.frames),
        (Some(RATE), Some(12), Some(FRAMES))
    );
    assert_eq!((report.objects, report.events), (2, 5));
    assert_eq!(report.bed.join(" "), "L R C LFE Lss Rss Lrs Rrs Lts Rts");
    assert_eq!(report.fps.as_deref(), Some("24"));
}

#[test]
fn the_ids_of_the_rules_are_their_own_and_errors_come_first() {
    let ids: std::collections::BTreeSet<_> = Rule::ALL.iter().map(|r| r.id()).collect();
    assert_eq!(ids.len(), Rule::ALL.len());
    assert!(Rule::ALL.is_sorted_by_key(|r| r.class()));
}

#[test]
fn a_column_is_held_to_each_element() {
    let missing = damf(HEADER, METADATA, &caf(11));
    assert_eq!(found(&missing), [("column.missing", 1)]);
    let extra = damf(HEADER, METADATA, &caf(13));
    assert_eq!(found(&extra), [("column.extra", 1)]);
}

#[test]
fn an_object_needs_a_position_from_its_first_event() {
    // no event at all: in DEE 6.7.0 the object went to the floor
    let none = metadata(
        "  - ID: 11\n    samplePos: 0\n    active: true\n    pos: [1, 1, 0]\n",
        "",
    );
    assert_eq!(found(&none), [("object.no_position", 1)]);
    assert_eq!(none.listed()[0].element.as_deref(), Some("11"));
    // one without a position, and the position later
    let later = metadata(
        "    pos: [1, 1, 0]\n",
        "  - ID: 11\n    samplePos: 9\n    pos: [1, 1, 0]\n",
    );
    assert_eq!(found(&later), [("object.no_position", 1)]);
    // an event of the same sample can give it
    let same = metadata(
        "    pos: [1, 1, 0]\n",
        "  - ID: 11\n    samplePos: 0\n    pos: [1, 1, 0]\n",
    );
    assert_eq!(found(&same), []);
    // the bed channels but one have no event: that is no fault, above
}

#[test]
fn an_object_that_starts_late_is_a_warning() {
    let late = metadata(
        "  - ID: 11\n    samplePos: 0\n",
        "  - ID: 11\n    samplePos: 5\n",
    );
    assert_eq!(found(&late), [("object.late_start", 1)]);
    assert_eq!(late.count(Class::Error), 0);
}

#[test]
fn two_values_at_one_sample_conflict_and_two_fields_do_not() {
    let last = "  - ID: 10\n    samplePos: 2000\n    pos: [0, 0, 0]\n";
    let add = |event: &str| metadata(last, &format!("{last}{event}"));
    let same = |fields: &str| format!("  - ID: 10\n    samplePos: 2000\n    {fields}\n");
    let conflict = add(&same("pos: [0, 0.5, 0]"));
    assert_eq!(found(&conflict), [("event.conflict", 1)]);
    let finding = &conflict.listed()[0];
    assert_eq!(finding.sample, Some(2000));
    assert_eq!(finding.line, Some(21));
    // the same value, however it is written, and another field
    assert_eq!(found(&add(&same("pos: [0.0, -0, 0e0]"))), []);
    assert_eq!(found(&add(&same("gain: -3"))), []);
    // the third event against the second, past one that agrees
    let third = add(&format!("{}{}", same("gain: -3"), same("gain: -4")));
    assert_eq!(found(&third), [("event.conflict", 1)]);
    // twice in the event itself
    assert_eq!(
        found(&metadata(last, &format!("{last}    pos: [1, 0, 0]\n"))),
        [("event.conflict", 1)]
    );
}

#[test]
fn an_event_out_of_order_is_a_warning_unless_it_contradicts() {
    let last = "  - ID: 10\n    samplePos: 2000\n    pos: [0, 0, 0]\n";
    let add = |event: &str| metadata(last, &format!("{last}{event}"));
    let late = add("  - ID: 10\n    samplePos: 1500\n    pos: [0, 0.5, 0]\n");
    assert_eq!(found(&late), [("event.order", 1)]);
    assert_eq!(late.count(Class::Error), 0);
    let against = add("  - ID: 10\n    samplePos: 1000\n    pos: [0, 0.5, 0]\n");
    assert_eq!(found(&against), [("event.conflict", 1), ("event.order", 1)]);
    // elements are ordered each by itself
    let other = add("  - ID: 11\n    samplePos: 1500\n    pos: [0, 0.5, 0]\n");
    assert_eq!(found(&other), []);
}

#[test]
fn an_event_lies_before_the_end_of_the_audio() {
    let event = "    samplePos: 2000\n";
    assert_eq!(found(&metadata(event, "    samplePos: 3999\n")), []);
    let end = metadata(event, "    samplePos: 4000\n");
    assert_eq!(found(&end), [("event.beyond_end", 1)]);
}

#[test]
fn an_event_belongs_to_an_element_of_the_header() {
    let last = "    pos: [0, 0, 0]\n";
    let report = metadata(last, &format!("{last}  - ID: 12\n    samplePos: 0\n"));
    assert_eq!(found(&report), [("event.unknown_id", 1)]);
}

/// Dolby's Conversion Tool writes an ID once for the events that follow each
/// other of one element.
#[test]
fn an_event_without_an_id_is_of_the_element_before_it() {
    let event = "  - ID: 10\n    samplePos: 2000\n";
    let report = metadata(event, "  - samplePos: 2000\n");
    assert_eq!(found(&report), []);
    // it is held to the element: another value at the sample before
    let report = metadata(event, "  - samplePos: 1000\n");
    assert_eq!(found(&report), [("event.conflict", 1)]);
    let first = metadata("  - ID: 0\n    samplePos: 0\n", "  - samplePos: 0\n");
    assert_eq!(found(&first), [("file.value", 1)]);
}

#[test]
fn the_two_rates_are_one() {
    let report = metadata("sampleRate: 48000", "sampleRate: 96000");
    assert_eq!(found(&report), [("rate.mismatch", 1)]);
    // on another clock nothing is known to be past the end
    let text = with(METADATA, "sampleRate: 48000", "sampleRate: 96000");
    let text = with(&text, "samplePos: 2000", "samplePos: 5000");
    assert_eq!(
        found(&damf(HEADER, &text, &caf(12))),
        [("rate.mismatch", 1)]
    );
    let none = metadata("sampleRate: 48000\n", "");
    assert_eq!(found(&none), [("file.value", 1)]);
}

#[test]
fn the_audio_is_24_bit_big_endian_integers() {
    let samples = vec![0; FRAMES as usize * 12 * 4];
    for (flags, bits) in [
        (1, 24),
        (3, 24),
        (4, 24),
        (1, 32),
        (0, 32),
        (2, 32),
        (0, 16),
    ] {
        let held = &samples[..FRAMES as usize * 12 * bits as usize / 8];
        let audio = caf_of(48e3, flags, bits, 12, held.len() as i64 + 4, held);
        let report = damf(HEADER, METADATA, &audio);
        assert_eq!(found(&report), [("audio.format", 1)], "{flags} {bits}");
    }
    let report = damf(HEADER, METADATA, b"RIFF....WAVE");
    assert_eq!(found(&report), [("audio.format", 1)]);
}

#[test]
fn little_endian_audio_is_a_warning_and_is_read_as_such() {
    let mut samples = vec![0; FRAMES as usize * 12 * 3];
    let size = samples.len() as i64 + 4;
    let off = "    samplePos: 2000\n    pos: [0, 0, 0]\n";
    let events = with(METADATA, off, &format!("{off}    active: false\n"));
    let report = damf(HEADER, &events, &caf_of(48e3, 2, 24, 12, size, &samples));
    assert_eq!(found(&report), [("audio.little_endian", 1)]);
    assert_eq!(report.count(Class::Error), 0);
    samples[(2000 * 12 + 10) * 3 + 2] = 0xF0; // -2^20 of 2^23: -18.1 dBFS
    let report = damf(HEADER, &events, &caf_of(48e3, 2, 24, 12, size, &samples));
    let sound = report.listed();
    let sound = sound.iter().find(|f| f.rule == Rule::InactiveSound);
    assert!(sound.unwrap().message.contains("-18.1 dBFS"), "{sound:?}");
    // the size of a frame is checked in it as well
    let mut audio = caf_of(48e3, 2, 24, 12, size, &samples);
    audio[39] += 1;
    let report = damf(HEADER, METADATA, &audio);
    assert_eq!(found(&report), [("audio.format", 1)]);
}

#[test]
fn the_data_chunk_is_as_long_as_it_says() {
    let samples = vec![0; FRAMES as usize * 12 * 3];
    let whole = samples.len() as i64 + 4;
    let sized = |size, samples: &[u8]| {
        let report = damf(HEADER, METADATA, &caf_of(48e3, 0, 24, 12, size, samples));
        (found(&report), report.frames)
    };
    let size = ("audio.size", 1);
    assert_eq!(sized(whole, &samples), (vec![], Some(FRAMES)));
    // never closed, longer than the file, no whole number of frames, cut short
    assert_eq!(sized(-1, &samples), (vec![size], Some(FRAMES)));
    assert_eq!(sized(whole + 36, &samples), (vec![size], Some(FRAMES)));
    let part = &samples[1..];
    assert_eq!(sized(whole - 1, part), (vec![size], Some(FRAMES - 1)));
    let cut = &samples[36..];
    assert_eq!(sized(whole, cut), (vec![size], Some(FRAMES - 1)));
}

#[test]
fn the_bed_has_the_order_of_the_encoder() {
    let text = with(HEADER, "channel: Lss", "channel: x");
    let text = with(&text, "channel: Lrs", "channel: Lss");
    let text = with(&text, "channel: x", "channel: Lrs");
    let report = damf(&text, METADATA, &caf(12));
    assert_eq!(report.counts().get(&Rule::BedOrder), Some(&2), "{report:?}");
    assert_eq!(report.counts().len(), 1);
    // a channel twice is one too
    let twice = header("channel: R\n", "channel: L\n");
    assert_eq!(found(&twice), [("bed.order", 1), ("bed.not_712", 1)]);
}

/// A bed can be in two parts, and has each of its channels once.
#[test]
fn a_bed_channel_is_in_one_bed() {
    let heights = "          - channel: Lts\n";
    let bed = &line("      - channels:");
    let parts = header(heights, &format!("{bed}{heights}"));
    assert_eq!(found(&parts), []);
    // a part before the one it follows in the order of the encoder
    let objects = &line("    objects:");
    let more = |channels: &str| {
        let text = with(HEADER, objects, &format!("{bed}{channels}{objects}"));
        damf(&text, METADATA, &caf(13))
    };
    let again = more("          - channel: L\n            ID: 12\n");
    assert_eq!(found(&again), [("bed.order", 1)]);
    assert!(again.listed()[0].message.contains("a second time"));
}

#[test]
fn a_bed_other_than_712_is_a_warning() {
    let report = header("          - channel: Rts\n            ID: 9\n", "");
    assert_eq!(found(&report), [("column.extra", 1), ("bed.not_712", 1)]);
    let text = with(HEADER, "          - channel: Rts\n            ID: 9\n", "");
    assert_eq!(
        found(&damf(&text, METADATA, &caf(11))),
        [("bed.not_712", 1)]
    );
}

#[test]
fn a_frame_rate_the_tools_do_not_list_is_a_warning() {
    assert_eq!(
        found(&header("fps: 24\n", "fps: 26\n")),
        [("fps.unlisted", 1)]
    );
    assert_eq!(found(&header("    fps: 24\n", "")), [("fps.unlisted", 1)]);
    // whether 25 is the one of the picture is not known
    let other = header("fps: 24\n", "fps: 25\n");
    assert_eq!(found(&other), []);
    assert_eq!(other.fps.as_deref(), Some("25"));
}

#[test]
fn an_id_names_one_element() {
    let report = header("      - ID: 11\n", "      - ID: 10\n");
    assert_eq!(
        found(&report),
        [("id.duplicate", 1), ("event.unknown_id", 1)]
    );
    let none = header("      - ID: 11\n", "      - ID: x\n");
    assert_eq!(found(&none), [("file.value", 1), ("event.unknown_id", 1)]);
}

#[test]
fn a_line_that_does_not_read_is_an_error() {
    let report = metadata("    gain: 0\n", "    gain 0\n");
    assert_eq!(found(&report), [("file.syntax", 1)]);
    assert_eq!(report.listed()[0].line, Some(10));
    let report = metadata("    gain: 0\n", "    gain: loud\n");
    assert_eq!(found(&report), [("file.value", 1)]);
    let report = metadata("samplePos: 2000", "samplePos: -1");
    assert_eq!(found(&report), [("file.value", 1)]);
}

/// The set with 0x100000 in the column of ID 10 from frame `from` to `to`.
fn sounding(events: &str, from: usize, to: usize) -> Report {
    let mut samples = vec![0; FRAMES as usize * 12 * 3];
    for frame in from..to {
        samples[(frame * 12 + 10) * 3] = 0xF0; // -2^20 of 2^23: -18.1 dBFS
    }
    let audio = caf_of(48e3, 0, 24, 12, samples.len() as i64 + 4, &samples);
    let last = "    samplePos: 2000\n    pos: [0, 0, 0]\n";
    damf(
        HEADER,
        &with(METADATA, last, &format!("{last}{events}")),
        &audio,
    )
}

#[test]
fn sound_where_an_object_is_not_active_is_a_warning() {
    let off = "    active: false\n";
    let on = "  - ID: 10\n    samplePos: 3000\n    active: true\n";
    let report = sounding(off, 2000, 2001);
    assert_eq!(found(&report), [("object.inactive_sound", 1)]);
    let finding = &report.listed()[0];
    assert_eq!(finding.element.as_deref(), Some("10"));
    assert_eq!(finding.sample, Some(2000));
    assert!(finding.message.contains("-18.1 dBFS"), "{finding:?}");
    assert_eq!(report.count(Class::Error), 0);
    // outside the stretch, before it and after it
    assert_eq!(found(&sounding(off, 0, 2000)), []);
    assert_eq!(found(&sounding(&format!("{off}{on}"), 3000, 4000)), []);
    assert_eq!(
        found(&sounding(&format!("{off}{on}"), 2999, 4000)),
        [("object.inactive_sound", 1)]
    );
    // the last sample of the audio
    assert_eq!(found(&sounding(off, 3999, 4000)).len(), 1);
    // active all along, and the last event of a sample counts
    assert_eq!(found(&sounding("", 0, 4000)), []);
}

/// Which column is whose is not known where one is missing.
#[test]
fn no_column_is_read_where_their_number_is_wrong() {
    let last = "    pos: [1, 1, 0]\n";
    let text = with(METADATA, last, &format!("{last}    active: false\n"));
    let text = with(&text, "    active: true\n    pos: [1", "    pos: [1");
    let report = damf(HEADER, &text, &caf(11));
    assert_eq!(found(&report), [("column.missing", 1)]);
}

#[test]
fn a_set_without_its_audio_is_checked_without_it() {
    let report = check_damf(
        HEADER.as_bytes(),
        Cursor::new(METADATA),
        None::<Cursor<Vec<u8>>>,
    )
    .unwrap();
    assert_eq!(found(&report), [("audio.absent", 1)]);
    assert_eq!(report.sample_rate, Some(RATE));
}

#[test]
fn a_rule_lists_twenty_findings_and_counts_all() {
    let events: String = (0..500)
        .map(|n| format!("  - ID: 99\n    samplePos: {n}\n"))
        .collect();
    let report = damf(HEADER, &format!("{METADATA}{events}"), &caf(12));
    assert_eq!(found(&report), [("event.unknown_id", 500)]);
    assert_eq!(report.listed().len(), 20);
}

#[test]
fn what_of_yaml_is_not_read_is_refused() {
    let check = |header: &str, metadata: &str| {
        refused(check_damf(
            header.as_bytes(),
            Cursor::new(metadata),
            Some(Cursor::new(caf(12))),
        ))
    };
    for value in ["&a 1", "*a", "!!int 1", "|", "{a: 1}"] {
        let text = with(METADATA, "gain: 0", &format!("gain: {value}"));
        assert!(check(HEADER, &text).contains("line 10"), "{value}");
    }
    assert!(check("hello: 1\n", METADATA).contains("neither"));
    assert!(check("\0\0", METADATA).contains("neither"));
    let two = with(HEADER, "    offset: 0\n", "  - type: home\n");
    assert!(check(&two, METADATA).contains("2 presentations"));
}

#[test]
fn a_set_past_a_limit_is_refused() {
    let check = |header: &str, metadata: &str| {
        refused(check_damf(
            header.as_bytes(),
            Cursor::new(metadata),
            Some(Cursor::new(caf(12))),
        ))
    };
    let long = "x".repeat(MAX_LINE + 1);
    assert!(check(HEADER, &format!("{METADATA}{long}")).contains("bytes of a line"));
    let long = format!("{METADATA}    zones: {}\n", "x".repeat(MAX_VALUE + 1));
    assert!(check(HEADER, &long).contains("bytes of a value"));
    let fields: String = (0..=MAX_FIELDS).map(|n| format!("    f{n}: 1\n")).collect();
    assert!(check(HEADER, &format!("{METADATA}{fields}")).contains("fields of an event"));
    let header = format!("{HEADER}{}", "#\n".repeat(MAX_HEADER as usize / 2));
    assert!(check(&header, METADATA).contains("bytes of the header"));
    let ids: String = (0..MAX_ELEMENTS)
        .map(|n| format!("      - ID: {}\n", n + 12))
        .collect();
    assert!(check(&format!("{HEADER}{ids}"), METADATA).contains("elements of the header"));
    let deep: String = (0..=MAX_DEPTH)
        .map(|n| format!("{}a: \n", " ".repeat(n)))
        .collect();
    assert!(check(HEADER, &format!("{METADATA}{deep}")).contains("inside each other"));
    // the fields of one sample, a few at a time, and those of all elements
    let event = |id: usize, n: usize| {
        let fields: String = (0..60)
            .map(|k| format!("    f{n}x{k}: {}\n", "x".repeat(200)))
            .collect();
        format!("  - ID: {id}\n    samplePos: 0\n{fields}")
    };
    let many: String = (0..5).map(|n| event(0, n)).collect();
    let why = check(HEADER, &format!("{METADATA}{many}"));
    assert!(why.contains("at one sample"), "{why}");
    // the elements of the header, the beds and the channels of them
    let ids = "      - ID: 9\n".repeat(MAX_ELEMENTS);
    assert!(check(&format!("{HEADER}{ids}"), METADATA).contains("elements of the header"));
    let bed = &line("      - channels:");
    let channels = "          - channel: L\n".repeat(MAX_ELEMENTS);
    let header = with(HEADER, bed, &format!("{bed}{channels}"));
    assert!(check(&header, METADATA).contains("elements of the header"));
    let header = with(HEADER, bed, &bed.repeat(MAX_ELEMENTS));
    assert!(check(&header, METADATA).contains("elements of the header"));
}

/// The bytes of one of the events that change `active`.
const SWITCH: usize = 24;

/// Whether the set is checked in a budget of `bytes`.
fn fits(header: &str, metadata: &str, audio: Option<&[u8]>, bytes: usize) -> bool {
    let header = damf::Header::read(header.as_bytes()).unwrap();
    let budget = &mut Budget::new(bytes);
    match damf::check_set(
        header,
        Cursor::new(metadata),
        audio.map(Cursor::new),
        budget,
    ) {
        Ok(_) => true,
        Err(e) => {
            assert!(e.to_string().contains("bytes held"), "{e}");
            false
        }
    }
}

/// The least budget the set is checked in, with an audio file of so many
/// columns or without one.
fn least(header: &str, metadata: &str, columns: Option<u32>) -> usize {
    let audio = columns.map(caf);
    let fits = |bytes| fits(header, metadata, audio.as_deref(), bytes);
    let (mut less, mut enough) = (0, MAX_HELD);
    assert!(fits(enough));
    while enough - less > 1 {
        let half = usize::midpoint(less, enough);
        *(if fits(half) { &mut enough } else { &mut less }) = half;
    }
    enough
}

/// `count` events of `id` that change `active`, from sample 2000 on.
fn flips(id: u32, count: usize) -> String {
    let flip = |n: usize| {
        let (sample, active) = (2000 + n, n % 2 == 1);
        format!("  - ID: {id}\n    samplePos: {sample}\n    active: {active}\n")
    };
    (0..count).map(flip).collect()
}

/// All that is held at one time is counted together, as it is allocated.
#[test]
fn what_is_held_of_a_set_has_one_limit() {
    let needs = |events: &str, columns| least(HEADER, &format!("{METADATA}{events}"), columns);
    let base = needs("", None);
    // 1000 switches are in a list of 1024, which grew from one of 512
    let list = 1024 * SWITCH;
    let one = needs(&flips(10, 1000), None);
    assert!((list + list / 2..list + list / 2 + base).contains(&one));
    let two = flips(10, 1000) + &flips(11, 1000);
    assert!(needs(&two, None) > 2 * list + list / 2);
    // the stretches made of them take as much again
    let sound = needs(&flips(10, 1000), Some(12));
    assert!(sound > 2 * list + list / 2);
    // and the elements before that one are gone by then
    assert!(sound < 3 * list + 2500, "{sound}");
    // those of an element in order are held as the file is read again for the
    // other one
    let late = [10, 9].map(|n| format!("  - ID: 11\n    samplePos: {n}\n    active: true\n"));
    let again = flips(10, 1000) + &late.concat() + &flips(11, 1000);
    assert!(needs(&again, None) > 2 * list + list / 2);

    // a list has room for four before it has one
    let event = |id: u32, sample: u32, field: &str| {
        format!("  - ID: {id}\n    samplePos: {sample}\n{field}")
    };
    const FIELD: usize = 4 * 56 + 16 + 4 * 8 + 16;
    const NAME: usize = 16 + 16;
    let field = "    a: [0]\n";
    let lates = |field: &str| -> String { (1..=1000).rev().map(|n| event(11, n, field)).collect() };
    let entry = 100;
    let bare = needs(&lates(""), None);
    assert!(bare > 999 * entry, "{bare}");
    let full = needs(&lates(field), None);
    assert!(full > bare + 990 * (FIELD + NAME), "{full} {bare}");
    let word = format!("    a: {}\n", "x".repeat(200));
    let words = needs(&lates(&word), None);
    assert!(words > bare + 999 * (200 + 4 * 56 + NAME), "{words} {bare}");
    // the fields of the last sample of each element, which count until all
    // events are read
    let ids: String = (12..1012).map(|id| format!("      - ID: {id}\n")).collect();
    let header = format!("{HEADER}{ids}");
    let givens = |field: &str| -> String { (12..1012).map(|id| event(id, 0, field)).collect() };
    let needs = |events: &str| least(&header, &format!("{METADATA}{events}"), None);
    let (none, given) = (needs(&givens("")), needs(&givens(field)));
    assert!(given > none + 200 * 1000, "{given} {none}");
    assert!(none > 1000 * 300, "{none}");
    // the latest sample of each element that has a late event
    let one: String = lates("");
    let each = |id| event(id, 2, "") + &event(id, 1, "");
    let each: String = (12..1012).map(each).collect();
    assert!(needs(&each) > needs(&one) + 1000 * 30);
    let both = needs(&(givens(field) + &lates(field)));
    let sum = given + 1000 * (entry + FIELD + NAME);
    assert!((sum - 2000..sum + 40_000).contains(&both), "{both} {sum}");
    // an ID that is there again is no element more
    let again = "      - ID: 9\n".repeat(1000);
    assert!(least(&format!("{HEADER}{again}"), METADATA, None) < 1000 * 200);
    // neither the fields count as the audio is read
    let many: String = (0..60).map(|n| format!("    a{n}{word}")).collect();
    let many = many.replace("    a: ", ": ");
    let ordered = format!("{METADATA}{}{}", flips(10, 1000), event(11, 2000, &many));
    let read = least(HEADER, &ordered, None);
    assert!(read < 3 * list, "{read}");
    assert!(least(HEADER, &ordered, Some(12)) < 3 * list + 2500);
    // nor what was read again
    let sounds = lates(field) + &flips(10, 1000);
    let sounds = format!("{METADATA}{sounds}");
    let most = least(HEADER, &sounds, None).max(base + 3 * list);
    assert!(least(HEADER, &sounds, Some(12)) <= most);
}

/// Events in the order of their samples take no more than the same events in
/// any other order: what is checked is not refused once it is sorted.
#[test]
fn a_set_put_in_order_is_not_refused() {
    let mut state = 1u32;
    let mut below = |n: u32| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 16) % n
    };
    let audio = caf(12);
    let mut late = 0;
    for set in 0..32 {
        // sets of many fields, of many switches, and of both
        let (samples, most, active) = (1 + below(60), below(12), below(4));
        let mut events: Vec<_> = (0..20 + below(200))
            .map(|_| {
                let (id, sample) = (8 + below(4), below(samples));
                let mut event = format!("  - ID: {id}\n    samplePos: {sample}\n");
                for _ in 0..below(most + 1) {
                    let value = match below(3) {
                        0 => "[0, 0, 0, 0, 0]".into(),
                        1 => "x".repeat(below(200) as usize + 1),
                        _ => "1".into(),
                    };
                    event += &format!("    k{}: {value}\n", below(40));
                }
                if below(4) < active {
                    event += &format!("    active: {}\n", below(2) == 0);
                }
                (id, sample, event)
            })
            .collect();
        match set % 4 {
            0 => {}
            // element after element, each in order
            1 => events.sort_by_key(|(id, sample, _)| (*id, *sample)),
            2 => events.sort_by_key(|(_, sample, _)| std::cmp::Reverse(*sample)),
            // one event out of order
            _ => {
                events.sort_by_key(|(_, sample, _)| *sample);
                let first = events.remove(0);
                events.push(first);
            }
        }
        let text = |events: &[(u32, u32, String)]| {
            let events: String = events.iter().map(|(.., event)| event.as_str()).collect();
            ["sampleRate: 48000", "events:", &events].join("\n")
        };
        let given = text(&events);
        events.sort_by_key(|(_, sample, _)| *sample);
        let ordered = text(&events);
        for audio in [None, Some(&*audio)] {
            let enough = least(HEADER, &given, audio.map(|_| 12));
            assert!(fits(HEADER, &ordered, audio, enough), "set {set}");
        }
        let report = damf(HEADER, &given, &audio);
        late += usize::from(report.counts().contains_key(&Rule::EventOrder));
        let report = damf(HEADER, &ordered, &audio);
        assert!(!report.counts().contains_key(&Rule::EventOrder));
    }
    assert!((16..=24).contains(&late), "{late}");
}

/// The names of the header are in its lists, and in the report.
#[test]
fn what_is_held_of_a_header_is_counted() {
    let bed = &line("      - channels:");
    let name = "x".repeat(200);
    let channels = format!("          - channel: {name}\n").repeat(1000);
    let header = with(HEADER, bed, &format!("{bed}{channels}"));
    assert!(least(&header, METADATA, None) > 1000 * (2 * 200 + 64));
}

#[test]
fn the_audio_of_too_many_channels_is_refused() {
    let audio = caf_of(48e3, 0, 24, MAX_CHANNELS + 1, 4, &[]);
    let result = check_damf(
        HEADER.as_bytes(),
        Cursor::new(METADATA),
        Some(Cursor::new(audio)),
    );
    assert!(refused(result).contains("audio channels"));
}

#[test]
fn quoted_values_and_comments_read_as_yaml_has_them() {
    let text = with(HEADER, "fps: 24\n", "fps: '24' # of the picture\n");
    let text = with(&text, "channel: L\n", "channel: \"\\x4c\"\n");
    let text = format!("\u{FEFF}# a set\n%YAML 1.2\n---\n{text}");
    assert_eq!(found(&damf(&text, METADATA, &caf(12))), []);
    // the mark after a document, and nothing but comments after it
    for end in ["...", "... # done\n\n# more\n"] {
        let report = damf(HEADER, &format!("{METADATA}{end}"), &caf(12));
        assert_eq!((found(&report), report.events), (vec![], 5));
    }
    for more in ["a: 1\n", "---\n", "...\n"] {
        let why = refused(check_damf(
            HEADER.as_bytes(),
            Cursor::new(format!("{METADATA}...\n{more}")),
            Some(Cursor::new(caf(12))),
        ));
        assert!(why.contains("second YAML document"), "{why}");
    }
    let crlf = METADATA.replace('\n', "\r\n");
    assert_eq!(found(&damf(HEADER, &crlf, &caf(12))), []);
    // a list in the column of its key
    let flat: String = METADATA
        .lines()
        .map(|l| format!("{}\n", l.strip_prefix("  ").unwrap_or(l)))
        .collect();
    let report = damf(HEADER, &flat, &caf(12));
    assert_eq!((found(&report), report.events), (vec![], 5));
}

// ---- the files of a set

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("oadec-inspect-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn the_files_of_a_set_are_opened_in_its_folder_alone() {
    let folder = Folder::new("beside");
    folder.write("s.atmos.metadata", METADATA);
    folder.write("s.atmos.audio", caf(12));
    let sound = folder.write("s.atmos", HEADER);
    assert_eq!(found(&check(&sound).unwrap()), []);
    std::fs::create_dir(folder.0.join("in")).unwrap();
    let inner = |name: &str| {
        let text = with(HEADER, "s.atmos.metadata", name);
        check(&folder.write("in/s.atmos", text))
    };
    // the file is there, and outside
    let whole = folder.0.join("s.atmos.metadata");
    for name in ["../s.atmos.metadata", whole.to_str().unwrap(), "./..", "."] {
        assert!(refused(inner(name)).contains("not in its folder"), "{name}");
    }
    for name in ["''", ""] {
        let why = refused(inner(name));
        assert!(why.contains("no file as its metadata"), "{why}");
    }
    let text = with(HEADER, "    audio: s.atmos.audio\n", "");
    let why = refused(check(&folder.write("t.atmos", text)));
    assert!(why.contains("no file as its audio"), "{why}");
    let text = with(HEADER, "s.atmos.metadata", "./s.atmos.metadata");
    let dotted = folder.write("t.atmos", text);
    assert_eq!(found(&check(&dotted).unwrap()), []);
    // nor is it asked whether one is there
    assert!(refused(inner("../none")).contains("not in its folder"));
    if cfg!(windows) {
        assert!(refused(inner("a:b")).contains("not in its folder"));
    }
    // a link in the folder that leads out of it
    let link = folder.0.join("in").join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&folder.0, &link).unwrap();
    #[cfg(windows)]
    {
        // a junction, which takes no right to make
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &folder.0])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    assert!(refused(inner("link/s.atmos.metadata")).contains("not in its folder"));
    #[cfg(unix)]
    std::fs::remove_file(&link).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(&link).unwrap();
    // a folder is no file, and one that is not there cannot be read
    assert!(refused(check(&folder.0)).contains("regular file"));
    assert!(matches!(inner("none"), Err(CheckError::Io { .. })));
    // the audio alone can be missing
    std::fs::remove_file(folder.0.join("s.atmos.audio")).unwrap();
    assert_eq!(found(&check(&sound).unwrap()), [("audio.absent", 1)]);
}

#[test]
fn a_master_is_told_by_its_first_bytes() {
    let folder = Folder::new("kind");
    let audio = folder.write("a", caf(1));
    assert!(refused(check(&audio)).contains("name its .atmos file"));
    let adm = folder.write("b", adm_file(&axml()));
    assert_eq!(check(&adm).unwrap().format, Format::Adm);
    let empty = folder.write("c", "");
    assert!(refused(check(&empty)).contains("neither"));
}

// ---- ADM

const BED: [&str; 10] = [
    "L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Lts", "Rts",
];

/// The track, stream and channel format numbered `n` of the type `kind`,
/// which has `blocks`.
fn chain(kind: u32, name: &str, n: u32, uid: u32, blocks: &str) -> String {
    let id = format!("{kind:04x}10{n:02x}");
    let pack = if kind == 1 {
        "00011001".into()
    } else {
        id.clone()
    };
    format!(
        "<audioChannelFormat audioChannelFormatID=\"AC_{id}\" typeLabel=\"{kind:04}\" typeDefinition=\"{name}\">{blocks}</audioChannelFormat>\n\
         <audioStreamFormat audioStreamFormatID=\"AS_{id}\"><audioChannelFormatIDRef>AC_{id}</audioChannelFormatIDRef><audioTrackFormatIDRef>AT_{id}_01</audioTrackFormatIDRef></audioStreamFormat>\n\
         <audioTrackFormat audioTrackFormatID=\"AT_{id}_01\"><audioStreamFormatIDRef>AS_{id}</audioStreamFormatIDRef></audioTrackFormat>\n\
         <audioTrackUID UID=\"ATU_{uid:08}\" sampleRate=\"48000\" bitDepth=\"24\"><audioTrackFormatIDRef>AT_{id}_01</audioTrackFormatIDRef><audioPackFormatIDRef>AP_{pack}</audioPackFormatIDRef></audioTrackUID>\n"
    )
}

fn block(rtime: &str, duration: &str) -> String {
    format!(
        "<audioBlockFormat rtime=\"{rtime}\" duration=\"{duration}\"><cartesian>1</cartesian><position coordinate=\"X\">0</position><position coordinate=\"Y\">1</position></audioBlockFormat>"
    )
}

/// A bed of 7.1.2 and an object of 4800 samples, 100 ms, in three blocks.
fn axml() -> String {
    let uids: String = (1..=10)
        .map(|n| format!("<audioTrackUIDRef>ATU_{n:08}</audioTrackUIDRef>"))
        .collect();
    let channels: String = (1..=10)
        .map(|n| format!("<audioChannelFormatIDRef>AC_000110{n:02x}</audioChannelFormatIDRef>"))
        .collect();
    let bed: String = (1..=10)
        .map(|n| {
            let label = BED[n as usize - 1];
            let block = format!(
                "<audioBlockFormat><speakerLabel>RC_{label}</speakerLabel></audioBlockFormat>"
            );
            chain(1, "DirectSpeakers", n, n, &block)
        })
        .collect();
    let blocks = [
        block("00:00:00.00000", "00:00:00.02500"),
        block("00:00:00.02500", "00:00:00.05000"),
        block("00:00:00.07500", "00:00:00.02500"),
    ]
    .concat();
    let object = chain(3, "Objects", 1, 11, &blocks);
    format!(
        "<?xml version=\"1.0\"?>\n<!-- a > b --><ebuCoreMain xmlns=\"urn:x\"><coreMetadata><format>\n<audioFormatExtended>\n\
         <audioProgramme audioProgrammeID=\"APR_1001\"><audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>\n\
         <audioContent audioContentID=\"ACO_1001\"><audioObjectIDRef>AO_1001</audioObjectIDRef><audioObjectIDRef>AO_100b</audioObjectIDRef></audioContent>\n\
         <audioObject audioObjectID=\"AO_1001\" start=\"00:00:00.00000\" duration=\"00:00:00.10000\"><audioPackFormatIDRef>AP_00011001</audioPackFormatIDRef>{uids}</audioObject>\n\
         <audioObject audioObjectID=\"AO_100b\" start=\"00:00:00.00000\" duration=\"00:00:00.10000\"><audioPackFormatIDRef>AP_00031001</audioPackFormatIDRef><audioTrackUIDRef>ATU_00000011</audioTrackUIDRef></audioObject>\n\
         <audioPackFormat audioPackFormatID=\"AP_00011001\" typeDefinition=\"DirectSpeakers\">{channels}</audioPackFormat>\n\
         <audioPackFormat audioPackFormatID=\"AP_00031001\" typeDefinition=\"Objects\"><audioChannelFormatIDRef>AC_00031001</audioChannelFormatIDRef></audioPackFormat>\n\
         {bed}{object}</audioFormatExtended></format></coreMetadata></ebuCoreMain>"
    )
}

/// An entry of `chna`: the column, the UID, the track and the pack.
type Entry = (u16, String, String, String);

/// The entries of the sound file.
fn chna() -> Vec<Entry> {
    (1..=11)
        .map(|n: u16| {
            let id = if n < 11 {
                format!("000110{n:02x}")
            } else {
                "00031001".into()
            };
            let pack = if n < 11 { "AP_00011001" } else { "AP_00031001" };
            (n, format!("ATU_{n:08}"), format!("AT_{id}_01"), pack.into())
        })
        .collect()
}

/// A WAVE file of 4800 samples in `channels` columns, whose `fmt ` says
/// `rate` and `bits`.
fn wave(channels: u16, rate: u32, bits: u16, chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let align = channels * bits.div_ceil(8);
    let mut fmt = Vec::new();
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(rate.to_le_bytes());
    fmt.extend((rate * u32::from(align)).to_le_bytes());
    fmt.extend(align.to_le_bytes());
    fmt.extend(bits.to_le_bytes());
    let data = vec![0; 4800 * usize::from(align)];
    let mut body = b"WAVE".to_vec();
    let own = [(b"fmt ", fmt), (b"data", data)];
    for (name, bytes) in own.iter().chain(chunks) {
        body.extend(*name);
        body.extend((bytes.len() as u32).to_le_bytes());
        body.extend(bytes);
        body.extend(vec![0; bytes.len() % 2]);
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn chna_bytes(entries: &[Entry]) -> Vec<u8> {
    let count = (entries.len() as u16).to_le_bytes();
    let mut out = [count, count].concat();
    for (column, uid, track, pack) in entries {
        out.extend(column.to_le_bytes());
        for (text, len) in [(uid, 12), (track, 14), (pack, 11)] {
            let mut field = text.as_bytes().to_vec();
            field.resize(len, 0);
            out.extend(field);
        }
        out.push(0);
    }
    out
}

fn adm_file(axml: &str) -> Vec<u8> {
    let chunks = [
        (b"axml", axml.as_bytes().to_vec()),
        (b"chna", chna_bytes(&chna())),
    ];
    wave(11, RATE, 24, &chunks)
}

fn adm(axml: &str) -> Report {
    check_adm(Cursor::new(adm_file(axml))).unwrap()
}

/// The file of `channels` columns with these two chunks.
fn adm_of(channels: u16, axml: &str, entries: &[Entry]) -> Report {
    let chunks = [
        (b"axml", axml.as_bytes().to_vec()),
        (b"chna", chna_bytes(entries)),
    ];
    check_adm(Cursor::new(wave(channels, RATE, 24, &chunks))).unwrap()
}

/// The sound file with `from` in its `axml` chunk made `to`.
fn edited(from: &str, to: &str) -> Vec<(&'static str, u64)> {
    found(&adm(&with(&axml(), from, to)))
}

#[test]
fn a_sound_adm_file_has_no_finding_and_says_what_it_holds() {
    let report = adm(&axml());
    assert_eq!(report.listed(), []);
    assert_eq!((report.objects, report.events), (1, 3));
    assert_eq!((report.channels, report.frames), (Some(11), Some(4800)));
    assert_eq!(report.bed.len(), 10);
    assert_eq!(report.rounded_ends, 0);
}

#[test]
fn a_reference_leads_somewhere() {
    // the end of each reference, one at a time
    for (from, to) in [
        (
            "<audioContentIDRef>ACO_1001<",
            "<audioContentIDRef>ACO_1002<",
        ),
        (
            "<audioPackFormatIDRef>AP_00031001</audioPackFormatIDRef></audioTrackUID>",
            "<audioPackFormatIDRef>AP_00031002</audioPackFormatIDRef></audioTrackUID>",
        ),
        (
            "<audioTrackFormatIDRef>AT_00031001_01</audioTrackFormatIDRef></audioStreamFormat>",
            "<audioTrackFormatIDRef>AT_00031002_01</audioTrackFormatIDRef></audioStreamFormat>",
        ),
        (
            "<audioStreamFormatIDRef>AS_00031001<",
            "<audioStreamFormatIDRef>AS_00031002<",
        ),
    ] {
        let rules = edited(from, to);
        assert!(
            rules.iter().any(|(rule, _)| *rule == "adm.chain"),
            "{to}: {rules:?}"
        );
    }
    // of the common definitions, which are not in the file
    let common = edited(
        "<audioTrackFormatIDRef>AT_00031001_01</audioTrackFormatIDRef></audioStreamFormat>",
        "<audioTrackFormatIDRef>AT_00010001_01</audioTrackFormatIDRef></audioStreamFormat>",
    );
    assert_eq!(common, []);
}

#[test]
fn an_element_is_led_to_from_a_programme() {
    // the content no longer names the object
    let lone = edited("<audioObjectIDRef>AO_100b</audioObjectIDRef>", "");
    assert_eq!(lone, [("adm.unreached", 2)], "the object and its track UID");
    let from = "<audioProgramme audioProgrammeID=\"APR_1001\"><audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>";
    // without one all there is can be played (BS.2127 clause 5.2.1)
    assert_eq!(edited(from, ""), [("adm.unreached", 1)]);
}

#[test]
fn a_track_uid_leads_to_a_channel_of_its_object() {
    // no stream format, no channel format on the way
    for (from, to) in [
        (
            "<audioStreamFormatIDRef>AS_00031001</audioStreamFormatIDRef>",
            "",
        ),
        (
            "<audioChannelFormatIDRef>AC_00031001</audioChannelFormatIDRef><audioTrack",
            "<audioTrack",
        ),
    ] {
        assert_eq!(edited(from, to), [("adm.chain", 1)], "{from}");
    }
    // into the channel of the other pack
    let other = edited(
        "<audioChannelFormatIDRef>AC_00031001</audioChannelFormatIDRef><audioTrack",
        "<audioChannelFormatIDRef>AC_0001100A</audioChannelFormatIDRef><audioTrack",
    );
    assert_eq!(other, [("adm.chain", 1)]);
    // as many UIDs as the pack has channels
    let less = edited(
        "<audioChannelFormatIDRef>AC_0001100a</audioChannelFormatIDRef></audioPackFormat>",
        "</audioPackFormat>",
    );
    assert_eq!(less, [("adm.chain", 2), ("bed.not_712", 1)]);
    // the track format, which is in chna as well: in one of the two is enough
    let track = "<audioTrackFormatIDRef>AT_00031001_01</audioTrackFormatIDRef><audioPack";
    let text = with(&axml(), track, "<audioPack");
    assert_eq!(found(&adm(&text)), []);
    let mut entries = chna();
    entries[10].2.clear();
    assert_eq!(found(&adm_of(11, &text, &entries)), [("adm.chain", 1)]);
    // and what is filled in is held to the rest of the file
    entries[10].2 = "AT_00031002_01".into();
    assert_eq!(found(&adm_of(11, &text, &entries)), [("adm.chain", 1)]);
    // so is the pack
    let pack = "<audioPackFormatIDRef>AP_00031001</audioPackFormatIDRef></audioTrackUID>";
    let bare = with(&axml(), pack, "</audioTrackUID>");
    assert_eq!(found(&adm(&bare)), []);
    // the channel format itself (BS.2076-2), in either
    entries[10].2 = "AC_00031001_00".into();
    assert_eq!(found(&adm_of(11, &text, &entries)), []);
    let channel = "<audioChannelFormatIDRef>AC_00031001</audioChannelFormatIDRef><audioPack";
    let text = with(&axml(), track, channel);
    assert_eq!(found(&adm_of(11, &text, &entries)), []);
}

#[test]
fn the_ids_of_an_adm_file_are_read_in_either_case_and_used_once() {
    let upper = edited("<audioObjectIDRef>AO_100b<", "<audioObjectIDRef>AO_100B<");
    assert_eq!(upper, []);
    let twice = with(
        &axml(),
        "audioTrackFormatID=\"AT_0001100a_01\"",
        "audioTrackFormatID=\"AT_00011009_01\"",
    );
    let report = adm(&twice);
    assert_eq!(report.counts().get(&Rule::DuplicateId), Some(&1));
}

#[test]
fn a_chna_chunk_gives_every_uid_a_column_and_every_column_a_uid() {
    let of = |edit: &dyn Fn(&mut Vec<Entry>)| {
        let mut entries = chna();
        edit(&mut entries);
        let chunks = [
            (b"axml", axml().into_bytes()),
            (b"chna", chna_bytes(&entries)),
        ];
        found(&check_adm(Cursor::new(wave(11, RATE, 24, &chunks))).unwrap())
    };
    assert_eq!(of(&|_| {}), []);
    // the last entry gone, on a column past the last, and on that of another
    assert_eq!(
        of(&|e| drop(e.pop())),
        [("column.missing", 1), ("column.unused", 1)]
    );
    assert_eq!(
        of(&|e| e[10].0 = 12),
        [("column.missing", 1), ("column.unused", 1)]
    );
    assert_eq!(
        of(&|e| e[10].0 = 10),
        [("column.unused", 1), ("column.shared", 1)]
    );
    // entries kept free, which are zeros
    assert_eq!(
        of(&|e| e.push((0, String::new(), String::new(), String::new()))),
        []
    );
    // no entry at all is no way out of the check
    assert_eq!(
        of(&|e| e.clear()),
        [("column.missing", 11), ("column.unused", 11)]
    );
    // another track, another pack, a UID of no element, one entry twice
    assert_eq!(
        of(&|e| e[10].2 = "AT_00031002_01".into()),
        [("adm.chain", 1)]
    );
    assert_eq!(of(&|e| e[10].3 = "AP_00011001".into()), [("adm.chain", 1)]);
    assert_eq!(
        of(&|e| e[10].1 = "ATU_00000012".into()),
        [("column.missing", 1), ("adm.chain", 1)]
    );
    assert_eq!(
        of(&|e| e[10] = e[9].clone()),
        [
            ("id.duplicate", 1),
            ("column.missing", 1),
            ("column.unused", 1),
            ("column.shared", 1)
        ]
    );
    // two columns exchanged: nothing of the file shows it but the labels of a
    // bed, which are of the element and not of the sound
    assert_eq!(of(&|e| (e[0].0, e[1].0) = (2, 1)), [("adm.bed_order", 1)]);
    let none = wave(11, RATE, 24, &[(b"axml", axml().into_bytes())]);
    assert_eq!(
        found(&check_adm(Cursor::new(none)).unwrap()),
        [("adm.chain", 1)]
    );
}

#[test]
fn blocks_follow_each_other() {
    let second = "rtime=\"00:00:00.02500\" duration=\"00:00:00.05000\"";
    assert_eq!(
        edited(
            second,
            "rtime=\"00:00:00.02500\" duration=\"00:00:00.05100\""
        ),
        [("adm.overlap", 1)]
    );
    assert_eq!(
        edited(
            second,
            "rtime=\"00:00:00.02500\" duration=\"00:00:00.04900\""
        ),
        [("adm.gap", 1)]
    );
    // before the first block and after the last
    let first = "rtime=\"00:00:00.00000\" duration=\"00:00:00.02500\"";
    assert_eq!(
        edited(
            first,
            "rtime=\"00:00:00.00100\" duration=\"00:00:00.02400\""
        ),
        [("adm.gap", 1)]
    );
    let last = "rtime=\"00:00:00.07500\" duration=\"00:00:00.02500\"";
    assert_eq!(
        edited(last, "rtime=\"00:00:00.07500\" duration=\"00:00:00.02400\""),
        [("adm.gap", 1)]
    );
    assert_eq!(
        edited(last, "rtime=\"00:00:00.07500\" duration=\"00:00:00.02600\""),
        [("event.beyond_end", 1)]
    );
    assert_eq!(
        edited(last, "rtime=\"00:00:00.10000\" duration=\"00:00:00.00000\""),
        [("event.beyond_end", 1), ("adm.gap", 1)]
    );
    // times that are none, or missing among several
    assert_eq!(
        edited(first, "rtime=\"0\" duration=\"00:00:00.02500\""),
        [("file.value", 1)]
    );
    assert_eq!(
        edited(second, "duration=\"00:00:00.05000\""),
        [("file.value", 1)]
    );
}

/// Up to 0.22.0 the start and the length of a block were rounded apart to the
/// 10 µs of the format, so an end can miss the next start by one; later the
/// length is what is left to it. Both are sound, and a unit more is not.
#[test]
fn the_rounding_of_the_time_code_is_no_gap() {
    let second = "rtime=\"00:00:00.02500\" duration=\"00:00:00.05000\"";
    let of = |duration: &str| {
        let to = format!("rtime=\"00:00:00.02500\" duration=\"{duration}\"");
        let report = adm(&with(&axml(), second, &to));
        (found(&report), report.rounded_ends)
    };
    assert_eq!(of("00:00:00.05000"), (vec![], 0));
    assert_eq!(of("00:00:00.04999"), (vec![], 1));
    assert_eq!(of("00:00:00.05001"), (vec![], 1));
    assert_eq!(of("00:00:00.04998"), (vec![("adm.gap", 1)], 0));
    assert_eq!(of("00:00:00.05002"), (vec![("adm.overlap", 1)], 0));
    // the same time in samples (BS.2076-2)
    assert_eq!(of("00:00:00.02400S48000"), (vec![], 0));
    assert_eq!(of("00:00:00.02399S48000"), (vec![("adm.gap", 1)], 0));
}

#[test]
fn an_adm_object_has_a_position_in_every_block() {
    let first = "duration=\"00:00:00.02500\"><cartesian>1</cartesian><position coordinate=\"X\">0</position><position coordinate=\"Y\">1</position></audioBlockFormat><audioBlockFormat rtime=\"00:00:00.02500\"";
    let without = with(first, "<position coordinate=\"Y\">1</position>", "");
    assert_eq!(edited(first, &without), [("object.no_position", 1)]);
    let word = with(first, "\"Y\">1<", "\"Y\">up<");
    assert_eq!(edited(first, &word), [("object.no_position", 1)]);
    let polar = with(first, "\"X\"", "\"azimuth\"");
    let polar = with(&polar, "\"Y\"", "\"elevation\"");
    assert_eq!(edited(first, &polar), []);
    let blocks = [
        block("00:00:00.00000", "00:00:00.02500"),
        block("00:00:00.02500", "00:00:00.05000"),
        block("00:00:00.07500", "00:00:00.02500"),
    ]
    .concat();
    assert_eq!(edited(&blocks, ""), [("object.no_position", 1)]);
}

#[test]
fn the_format_of_an_adm_file_is_that_of_its_audio() {
    let uid = "UID=\"ATU_00000011\" sampleRate=\"48000\" bitDepth=\"24\"";
    assert_eq!(
        edited(
            uid,
            "UID=\"ATU_00000011\" sampleRate=\"96000\" bitDepth=\"24\""
        ),
        [("rate.mismatch", 1)]
    );
    assert_eq!(
        edited(
            uid,
            "UID=\"ATU_00000011\" sampleRate=\"48000\" bitDepth=\"16\""
        ),
        [("audio.format", 1)]
    );
    // the object ends with the audio
    let object = "AO_100b\" start=\"00:00:00.00000\" duration=\"00:00:00.10000\"";
    let rules = edited(
        object,
        "AO_100b\" start=\"00:00:00.00000\" duration=\"00:00:00.11000\"",
    );
    assert_eq!(rules, [("event.beyond_end", 1), ("adm.gap", 1)]);
    // 16 bits agree with themselves and are outside the profile
    let text = axml().replace("bitDepth=\"24\"", "bitDepth=\"16\"");
    let chunks = [(b"axml", text.into_bytes()), (b"chna", chna_bytes(&chna()))];
    assert_eq!(
        found(&check_adm(Cursor::new(wave(11, RATE, 16, &chunks))).unwrap()),
        [("audio.profile", 1)]
    );
}

#[test]
fn the_chunks_of_a_wave_file_are_as_long_as_they_say() {
    let sound = adm_file(&axml());
    let cut = &sound[..sound.len() - 8];
    let report = check_adm(Cursor::new(cut)).unwrap();
    assert_eq!(
        report.counts().get(&Rule::AudioSize),
        Some(&2),
        "{report:?}"
    );
    // the size of the whole file
    let mut wrong = sound.clone();
    wrong[4] ^= 8;
    let report = check_adm(Cursor::new(wrong)).unwrap();
    assert_eq!(found(&report), [("audio.size", 1)]);
    // the sizes of an RF64 file are in its ds64 chunk
    let data = 4800 * 33;
    let mut long = b"RF64\xFF\xFF\xFF\xFFWAVEds64\x1C\0\0\0".to_vec();
    long.extend((sound.len() as u64 - 8 + 36).to_le_bytes());
    long.extend((data as u64).to_le_bytes());
    long.extend([0; 12]);
    long.extend(&sound[12..]);
    let at = long.windows(4).position(|w| w == b"data").unwrap();
    long[at + 4..at + 8].fill(0xFF);
    let report = check_adm(Cursor::new(&long)).unwrap();
    assert_eq!(report.listed(), []);
    assert_eq!(report.frames, Some(4800));
}

#[test]
fn a_bed_of_an_adm_file_is_known_by_its_labels() {
    assert_eq!(edited("RC_Rts", "RC_Rtr"), [("bed.not_712", 1)]);
}

#[test]
fn xml_that_ends_or_does_not_nest_is_an_error() {
    let text = axml();
    let cut = &text[..text.len() / 2];
    assert_eq!(found(&adm(cut)), [("file.syntax", 1)]);
    assert_eq!(
        edited("</audioContent>", "</audioconten>"),
        [("file.syntax", 1)]
    );
    assert_eq!(edited("ACO_1001</", "&nbsp;</"), [("file.syntax", 1)]);
    let two = with(
        &text,
        "<audioFormatExtended>",
        "<audioFormatExtended></audioFormatExtended><audioFormatExtended>",
    );
    assert_eq!(found(&adm(&two)), [("adm.chain", 1)]);
}

#[test]
fn xml_opens_nothing_and_knows_no_entity_of_its_own() {
    for declaration in [
        "<!DOCTYPE a SYSTEM \"a.dtd\">",
        "<!DOCTYPE a [<!ENTITY b SYSTEM \"b.xml\">]>",
        "<!DOCTYPE a [<!ENTITY b \"bbbb\"><!ENTITY c \"&b;&b;&b;\">]>",
    ] {
        let text = with(&axml(), "<!-- a > b -->", declaration);
        let why = refused(check_adm(Cursor::new(adm_file(&text))));
        assert!(why.contains("document type"), "{why}");
    }
}

#[test]
fn an_adm_file_past_a_limit_is_refused() {
    let check = |from: &str, to: String| {
        let text = with(&axml(), from, &to);
        refused(check_adm(Cursor::new(adm_file(&text))))
    };
    let root = "<audioFormatExtended>";
    let deep = "<a>".repeat(MAX_DEPTH);
    assert!(check(root, format!("{root}{deep}")).contains("inside each other"));
    let long = format!("{root}<a b=\"{}\"/>", "x".repeat(MAX_TAG));
    assert!(check(root, long).contains("bytes of an XML tag"));
    let many: String = (0..=MAX_FIELDS).map(|n| format!(" a{n}=\"\"")).collect();
    assert!(check(root, format!("{root}<a{many}/>")).contains("attributes"));
    let packs: String = (0..MAX_ELEMENTS)
        .map(|n| format!("<audioPackFormat audioPackFormatID=\"AP_{n}x\"/>"))
        .collect();
    assert!(check(root, format!("{root}{packs}")).contains("elements of the ADM"));
    let uids = "<audioTrackUIDRef>ATU_00000001</audioTrackUIDRef>".repeat(MAX_REFERENCES);
    let object = "<audioObject audioObjectID=\"AO_1001\" start=\"00:00:00.00000\" duration=\"00:00:00.10000\">";
    assert!(check(object, format!("{object}{uids}")).contains("references"));
    // no ADM at all
    let plain = wave(11, RATE, 24, &[]);
    assert!(refused(check_adm(Cursor::new(plain))).contains("no axml chunk"));
}

/// What comes in pieces reads as what comes whole.
#[test]
fn a_short_read_changes_nothing() {
    struct Slow(Cursor<Vec<u8>>);
    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(7);
            self.0.read(&mut buf[..n])
        }
    }
    impl Seek for Slow {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    let file = adm_file(&with(
        &axml(),
        "0.02500\" duration=\"00:00:00.05000",
        "0.02400\" duration=\"00:00:00.05000",
    ));
    let whole = check_adm(Cursor::new(file.clone())).unwrap();
    assert_eq!(whole.counts().len(), 2);
    assert_eq!(check_adm(Slow(Cursor::new(file))).unwrap(), whole);
}

// ---- one rule at a time

/// The audio of the set with these flags, and another size of its data chunk.
fn coded(flags: u32, size: Option<i64>) -> Vec<u8> {
    let samples = vec![0; FRAMES as usize * 12 * 3];
    let size = size.unwrap_or(samples.len() as i64 + 4);
    caf_of(48e3, flags, 24, 12, size, &samples)
}

/// A master for each rule, with the fault the rule is for and no other.
fn faults() -> Vec<(Rule, Report)> {
    let last = "    samplePos: 2000\n    pos: [0, 0, 0]\n";
    let add = |event: &str| metadata(last, &format!("{last}{event}"));
    let entries = |edit: &dyn Fn(&mut Vec<Entry>), channels| {
        let mut entries = chna();
        edit(&mut entries);
        adm_of(channels, &axml(), &entries)
    };
    let second = |rtime: &str, duration: &str| {
        let from = "rtime=\"00:00:00.02500\" duration=\"00:00:00.05000\"";
        let to = format!("rtime=\"{rtime}\" duration=\"{duration}\"");
        adm(&with(&axml(), from, &to))
    };
    let content = "<audioContent audioContentID=\"ACO_1001\"><audioObjectIDRef>AO_1001</audioObjectIDRef><audioObjectIDRef>AO_100b</audioObjectIDRef></audioContent>";
    let order = with(HEADER, "channel: L\n", "channel: x\n");
    let order = with(&order, "channel: R\n", "channel: L\n");
    let order = with(&order, "channel: x\n", "channel: R\n");
    let bed = "          - channel: Rts\n            ID: 9\n";
    let bits = axml().replace("bitDepth=\"24\"", "bitDepth=\"16\"");
    let bits = [(b"axml", bits.into_bytes()), (b"chna", chna_bytes(&chna()))];
    vec![
        (Rule::Syntax, metadata("gain: 0", "gain 0")),
        (Rule::Value, metadata("gain: 0", "gain: loud")),
        (
            Rule::DuplicateId,
            adm(&with(&axml(), content, &content.repeat(2))),
        ),
        (Rule::ColumnMissing, damf(HEADER, METADATA, &caf(11))),
        (Rule::ColumnExtra, damf(HEADER, METADATA, &caf(13))),
        (Rule::NoPosition, metadata("    pos: [1, 1, 0]\n", "")),
        (
            Rule::Conflict,
            add("  - ID: 10\n    samplePos: 2000\n    pos: [1, 0, 0]\n"),
        ),
        (
            Rule::BeyondEnd,
            metadata("samplePos: 2000", "samplePos: 4000"),
        ),
        (Rule::UnknownId, add("  - ID: 12\n    samplePos: 0\n")),
        (Rule::RateMismatch, metadata("Rate: 48000", "Rate: 44100")),
        (Rule::AudioFormat, damf(HEADER, METADATA, &coded(1, None))),
        (Rule::AudioSize, damf(HEADER, METADATA, &coded(0, Some(-1)))),
        (Rule::BedOrder, damf(&order, METADATA, &caf(12))),
        (
            Rule::Chain,
            entries(&|e| e[10].2 = "AT_00031002_01".into(), 11),
        ),
        (Rule::Overlap, second("00:00:00.02400", "00:00:00.05100")),
        (
            Rule::BedNot712,
            damf(&with(HEADER, bed, ""), METADATA, &caf(11)),
        ),
        (Rule::Gap, second("00:00:00.02600", "00:00:00.04900")),
        (
            Rule::Unreached,
            adm(&with(
                &axml(),
                "<audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>",
                "</audioProgramme>",
            )),
        ),
        (Rule::ColumnUnused, entries(&|_| {}, 12)),
        (
            Rule::AdmBedOrder,
            entries(&|e| (e[0].0, e[1].0) = (2, 1), 11),
        ),
        (Rule::EventOrder, add("  - ID: 10\n    samplePos: 1500\n")),
        (
            Rule::LateStart,
            metadata("ID: 11\n    samplePos: 0", "ID: 11\n    samplePos: 5"),
        ),
        (
            Rule::InactiveSound,
            sounding("    active: false\n", 2000, 2001),
        ),
        (Rule::Fps, header("fps: 24", "fps: 26")),
        (
            Rule::AudioAbsent,
            check_damf(
                HEADER.as_bytes(),
                Cursor::new(METADATA),
                None::<Cursor<Vec<u8>>>,
            )
            .unwrap(),
        ),
        (Rule::LittleEndian, damf(HEADER, METADATA, &coded(2, None))),
        (
            Rule::AudioProfile,
            check_adm(Cursor::new(wave(11, RATE, 16, &bits))).unwrap(),
        ),
        (Rule::ColumnShared, entries(&|e| e[10].0 = 10, 10)),
    ]
}

/// Neither is a rule silent on its fault, nor does another speak of it.
#[test]
fn every_rule_finds_its_fault_and_no_other_does() {
    let faults = faults();
    let rules: Vec<_> = faults.iter().map(|(rule, _)| *rule).collect();
    assert_eq!(rules, Rule::ALL);
    for (rule, report) in &faults {
        let found: Vec<_> = report.counts().keys().collect();
        assert_eq!(found, [rule], "{report:?}");
        let error = rule.class() == Class::Error;
        assert_eq!(report.count(Class::Error) > 0, error, "{}", rule.id());
    }
}

// ---- what is valid and other tools write, or is no text of this kind

/// However many lines do not read, the first are held and the rest counted.
#[test]
fn lines_that_do_not_read_are_counted_and_not_held() {
    let bad = "x\n".repeat(100_000);
    let header = format!("{bad}{HEADER}");
    let held = damf::Header::read(header.as_bytes()).unwrap().bad;
    assert_eq!((held.listed.len(), held.count), (MAX_LISTED, 100_000));
    let report = damf(&header, &format!("{METADATA}{bad}"), &caf(12));
    assert_eq!(found(&report), [("file.syntax", 200_000)]);
    assert_eq!(report.listed().len(), MAX_LISTED);
}

/// The first field of an item can be any of them.
#[test]
fn an_element_of_the_header_begins_with_any_field() {
    let text = with(HEADER, "- ID: 10\n", "- name: Voice\n        ID: 10\n");
    let text = with(
        &text,
        "- channel: L\n",
        "- name: Left\n            channel: L\n",
    );
    let text = with(
        &text,
        "- channel: R\n            ID: 1\n",
        "- ID: 1\n            channel: R\n",
    );
    let report = damf(&text, METADATA, &caf(12));
    assert_eq!((found(&report), report.objects), (vec![], 2));
    assert_eq!(report.bed.len(), 10);
    // one that names neither is an element without an ID
    let none = header("- ID: 11\n", "- name: Voice\n");
    assert_eq!(found(&none), [("file.value", 1), ("event.unknown_id", 1)]);
}

#[test]
fn a_field_given_twice_is_told() {
    for (from, to) in [
        ("ID: 10\n", "ID: 12\n        ID: 10\n"),
        ("channel: L\n", "channel: R\n            channel: L\n"),
        ("fps: 24\n", "fps: 25\n    fps: 24\n"),
        ("    audio: s", "    audio: t\n    audio: s"),
        ("    metadata: s", "    metadata: t\n    metadata: s"),
    ] {
        assert_eq!(found(&header(from, to)), [("file.syntax", 1)], "{from}");
    }
    let rate = metadata("sampleRate: 48000\n", "sampleRate: 1\nsampleRate: 48000\n");
    assert_eq!(found(&rate), [("file.syntax", 1)]);
    // of an event, where the same value twice says nothing else
    let id = "  - ID: 10\n    samplePos: 2000\n";
    for (more, count) in [
        ("    ID: 11\n", 1),
        ("    ID: 10\n", 0),
        ("    ID: 010\n", 0),
        ("    ID: +10\n", 0),
        ("    samplePos: 2001\n", 1),
        ("    samplePos: 2000\n", 0),
        ("    samplePos: +2000\n", 0),
        ("    samplePos: 2000.0\n    samplePos: 2000\n", 1),
    ] {
        let report = metadata(id, &format!("{id}{more}"));
        let conflicts = report.counts().get(&Rule::Conflict).copied();
        assert_eq!(conflicts.unwrap_or_default(), count, "{more}");
        assert_eq!(report.counts().len() as u64, count, "{report:?}");
    }
    // `10.0` is no ID, before one or after it
    let first = metadata(id, &id.replace("10", "10.0\n    ID: 10"));
    assert_eq!(found(&first), [("event.conflict", 1)]);
    let message = &first.listed()[0].message;
    assert!(
        message.contains("ID is both \"10.0\" and \"10\""),
        "{message}"
    );
    let last = metadata(id, &format!("{id}    ID: 10.0\n"));
    assert_eq!(found(&last), [("file.value", 1)]);
}

#[test]
fn white_space_of_yaml_is_a_space_or_a_tab() {
    let tabs = |text: &str| text.replace('~', "\t");
    let text = with(HEADER, "fps: 24\n", &tabs("fps:~24~# of the picture\n"));
    let text = with(&text, "- ID: 10\n", "-\tID: 10\n");
    let events = with(METADATA, "pos: [0, 1, 0]", "pos: [0, 1, 0]\t# note");
    let events = with(&events, "gain: 0", "gain:  0\t# dB");
    let events = with(
        &events,
        "pos: [-1, 1, 0]",
        "my-own field: \n    pos: [-1, 1, 0]",
    );
    let report = damf(&text, &events, &caf(12));
    assert_eq!((found(&report), report.events), (vec![], 5));
    assert_eq!(report.fps.as_deref(), Some("24"));
    // a mark within a word is part of it
    let word = header("fps: 24\n", "fps: 2#4:6 # 8\n");
    assert_eq!(word.fps.as_deref(), Some("2#4:6"));
    let infinite = metadata("gain: 0", "gain: -.inf");
    assert_eq!(found(&infinite), []);
}

/// A value in quotes that does not read says why.
#[test]
fn a_quoted_value_reads_or_says_why() {
    let every = "\"\\0\\a\\b\\t\\n\\v\\f\\r\\e\\ \\\"\\/\\\\\\N\\_\\L\\P\\x41\\u0041\\U00000041\"";
    let note = |value: &str| header("fps: 24\n", &format!("fps: 24\n    note: {value}\n"));
    assert_eq!(found(&note(every)), []);
    let fps = header("fps: 24\n", "fps: \"2\\r\\x34\"\n");
    assert_eq!(fps.fps.as_deref(), Some("2\r4"));
    for (value, says) in [
        ("\"\\q\"", "an escape"),
        ("\"\\x4\"", "an escape"),
        ("\"\\x+1\"", "an escape"),
        ("\"\\u+032\\u+034\"", "an escape"),
        ("\"\\u41", "an escape"),
        ("\"\\U0011FFFF\"", "an escape"),
        ("'a' b", "text after a quoted value"),
        ("'a'#b", "text after a quoted value"),
    ] {
        let report = note(value);
        assert_eq!(found(&report), [("file.syntax", 1)], "{value}");
        let message = &report.listed()[0].message;
        assert!(message.contains(says), "{value}: {message}");
    }
    // a word is quoted once
    let loud = metadata("gain: 0", "gain: loud");
    assert_eq!(
        loud.listed()[0].message,
        "gain is \"loud\", which it does not take"
    );
}

/// What is sound YAML and not read is no error of the file.
#[test]
fn a_value_of_several_lines_is_refused() {
    let refuses = |from: &str, to: &str| {
        let text = with(HEADER, from, to);
        refused(check_damf(
            text.as_bytes(),
            Cursor::new(METADATA),
            Some(Cursor::new(caf(12))),
        ))
    };
    let fps = "    fps: 24\n";
    for more in ["note: a\n      b", "note: \n      b", "note: 'a\n      b'"] {
        let why = refuses(fps, &format!("{fps}    {more}\n"));
        assert!(
            why.contains("another line") || why.contains("on its line"),
            "{why}"
        );
    }
    // not deeper than its key it is of nothing
    let report = header(fps, &format!("{fps}    note: a\n    b\n"));
    assert_eq!(found(&report), [("file.syntax", 1)]);
}

#[test]
fn text_of_another_encoding_is_refused() {
    let wide = |text: &str, big: bool| -> Vec<u8> {
        let units = text.encode_utf16();
        units
            .flat_map(|u| {
                if big {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                }
            })
            .collect()
    };
    let axml = axml();
    let marked = format!("\u{FEFF}{axml}");
    let scalars = |big: bool| -> Vec<u8> {
        let marked = marked.chars().map(u32::from);
        marked
            .flat_map(|c| {
                if big {
                    c.to_be_bytes()
                } else {
                    c.to_le_bytes()
                }
            })
            .collect()
    };
    for bytes in [
        wide(&axml, false),
        wide(&axml, true),
        wide(&marked, false),
        wide(&marked, true),
        scalars(false),
        scalars(true),
    ] {
        let file = wave(11, RATE, 24, &[(b"axml", bytes)]);
        assert!(refused(check_adm(Cursor::new(file))).contains("UTF-16"));
    }
    let marked = format!("\u{FEFF}{METADATA}");
    for bytes in [
        wide(METADATA, false),
        wide(METADATA, true),
        wide(&marked, false),
        wide(&marked, true),
    ] {
        let set = check_damf(
            HEADER.as_bytes(),
            Cursor::new(bytes),
            Some(Cursor::new(caf(12))),
        );
        assert!(refused(set).contains("not in UTF-8"));
    }
}

/// The set of [`sounding`] whose events of ID 10 have `active` so, at these
/// samples, in this order.
fn switched(switches: &[(u32, bool)], from: usize, to: usize) -> Option<u64> {
    let events: String = switches
        .iter()
        .map(|(sample, active)| {
            format!("  - ID: 10\n    samplePos: {sample}\n    active: {active}\n")
        })
        .collect();
    let report = sounding(&events, from, to);
    assert_eq!(report.count(Class::Error), 0, "{report:?}");
    report.counts().get(&Rule::InactiveSound).copied()
}

/// What is active when goes by the samples and not by the lines.
#[test]
fn active_is_read_in_the_order_of_the_samples() {
    let on_again = [(2500, false), (2200, true), (3000, true)];
    assert_eq!(switched(&on_again, 3100, 3500), None);
    assert_eq!(switched(&on_again, 2600, 2700), Some(1));
    let off_again = [(2100, false), (3000, true), (2500, false), (3500, false)];
    assert_eq!(switched(&off_again, 3600, 3800), Some(1));
    assert_eq!(switched(&off_again, 3100, 3400), None);
    // the last of all, out of order
    assert_eq!(
        switched(&[(3000, true), (2500, false)], 2600, 2700),
        Some(1)
    );
    assert_eq!(switched(&[(3000, true), (2500, false)], 3100, 3200), None);
    // all of them are kept where one is out of order, and what changes nothing
    // is not where none is
    let same: String = (0..1000)
        .map(|_| "  - ID: 10\n    samplePos: 3000\n    active: true\n")
        .collect();
    let late = format!("{same}  - ID: 10\n    samplePos: 2500\n    active: true\n");
    let base = least(HEADER, METADATA, None);
    assert!(least(HEADER, &format!("{METADATA}{same}"), None) < base + SWITCH * 64);
    assert!(least(HEADER, &format!("{METADATA}{late}"), None) > SWITCH * (1024 + 512));
}

#[test]
fn a_chunk_of_a_caf_file_is_read_to_its_end_and_once() {
    let sound = caf(12);
    // 16 bytes less of desc, which the data chunk then follows
    let mut short = sound.clone();
    short.drain(36..52);
    short[19] = 16;
    let report = damf(HEADER, METADATA, &short);
    assert_eq!(found(&report), [("audio.format", 1)]);
    for again in [&sound[8..52], b"data\0\0\0\0\0\0\0\x04\0\0\0\0"] {
        let report = damf(HEADER, METADATA, &[&sound, again].concat());
        assert_eq!(found(&report), [("file.syntax", 1)]);
    }
    let never_closed = b"data\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\0\0\0\0";
    let report = damf(HEADER, METADATA, &[&sound[..], never_closed].concat());
    assert_eq!(found(&report), [("file.syntax", 1)]);
}

/// The message of an odd format says what is odd in it.
#[test]
fn an_audio_format_is_told_by_what_is_wrong() {
    let says = |at: usize, value: u8| {
        let mut audio = caf(12);
        audio[at] = value;
        let report = damf(HEADER, METADATA, &audio);
        assert_eq!(found(&report), [("audio.format", 1)]);
        report.listed()[0].message.clone()
    };
    assert!(says(35, 4).contains("format flags 0x4"));
    assert!(says(43, 2).contains("packets of 2 frames"));
    assert!(says(35, 1).contains("24-bit big-endian floats"));
}

/// The sound ADM file with `chunk` made `to`.
fn chunked(chunk: &[u8; 4], to: &[u8]) -> Result<Report, CheckError> {
    let sound = adm_file(&axml());
    let mut body = b"WAVE".to_vec();
    let mut at = 12;
    while at < sound.len() {
        let size = le(&sound[at + 4..at + 8]);
        let held = &sound[at + 8..at + 8 + size];
        let bytes = if sound[at..at + 4] == *chunk {
            to
        } else {
            held
        };
        body.extend(&sound[at..at + 4]);
        body.extend((bytes.len() as u32).to_le_bytes());
        body.extend(bytes);
        body.extend(vec![0; bytes.len() % 2]);
        at += 8 + size + size % 2;
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    check_adm(Cursor::new(out))
}

fn le(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes.try_into().unwrap()) as usize
}

#[test]
fn a_chna_chunk_without_entries_is_checked_all_the_same() {
    let nothing = [("column.missing", 11), ("column.unused", 11)];
    assert_eq!(found(&chunked(b"chna", &[0; 4]).unwrap()), nothing);
    let short = [
        ("column.missing", 11),
        ("audio.size", 1),
        ("column.unused", 11),
    ];
    for bytes in [&[][..], &[0; 2], &[11, 0, 11]] {
        assert_eq!(found(&chunked(b"chna", bytes).unwrap()), short);
    }
    // more said than there are
    let mut entries = chna_bytes(&chna());
    entries[2] = 12;
    assert_eq!(
        found(&chunked(b"chna", &entries).unwrap()),
        [("adm.chain", 1)]
    );
}

#[test]
fn the_format_chunk_of_a_wave_file_is_read_to_its_end() {
    let usual = [1u16, 11, 48_000, 0, 0, 0, 33, 24]; // the rate is two words
    let mut plain: Vec<u8> = usual.iter().flat_map(|w| w.to_le_bytes()).collect();
    plain[8..12].copy_from_slice(&(48_000u32 * 33).to_le_bytes());
    assert_eq!(found(&chunked(b"fmt ", &plain).unwrap()), []);
    let guid = |code: u8| {
        let mut guid = b"\0\0\0\0\0\0\x10\0\x80\0\0\xAA\0\x38\x9B\x71".to_vec();
        guid[0] = code;
        guid
    };
    let long = |own: u16, bits: u16, guid: &[u8]| {
        let mut long = plain.clone();
        long[..2].copy_from_slice(&[0xFE, 0xFF]);
        long.extend(own.to_le_bytes());
        long.extend(bits.to_le_bytes());
        long.extend([0; 4]);
        long.extend(guid);
        long
    };
    let sound = long(22, 24, &guid(1));
    assert_eq!(found(&chunked(b"fmt ", &sound).unwrap()), []);
    // its last bytes missing, or not said to be there
    let format = [("audio.format", 1)];
    for bytes in [
        &sound[..16],
        &sound[..38],
        &long(0, 24, &guid(1)),
        &plain[..14],
        &[],
    ] {
        assert_eq!(
            found(&chunked(b"fmt ", bytes).unwrap()),
            format,
            "{bytes:?}"
        );
    }
    // the bits that are used are those a track UID says
    let used = chunked(b"fmt ", &long(22, 20, &guid(1))).unwrap();
    assert_eq!(found(&used), [("audio.format", 11), ("audio.profile", 1)]);
    let listed = used.listed();
    let profile = listed.iter().find(|f| f.rule == Rule::AudioProfile);
    let profile = profile.unwrap();
    assert!(profile.message.contains("20-bit integers in 24 bits"));
    // more bits than there are, and an extension longer than the chunk
    for (bytes, says) in [
        (long(22, 25, &guid(1)), "25 of 24 bits"),
        (long(23, 24, &guid(1)), "it has 40, and says 23"),
    ] {
        let report = chunked(b"fmt ", &bytes).unwrap();
        assert_eq!(found(&report), format);
        assert!(report.listed()[0].message.contains(says), "{report:?}");
    }
    // no fault, and not read: another sub-format, another code
    let other = [&[1, 0, 0, 0][..], &[7; 12]].concat();
    for bytes in [long(22, 24, &other), long(22, 24, &guid(2))] {
        let why = refused(chunked(b"fmt ", &bytes));
        assert!(why.contains("format"), "{why}");
    }
    plain[0] = 0x55;
    assert!(refused(chunked(b"fmt ", &plain)).contains("WAVE format 85"));
    // floats are read, and outside the profile
    plain[0] = 3;
    let float = chunked(b"fmt ", &plain).unwrap();
    assert_eq!(found(&float), [("audio.profile", 1)]);
}

#[test]
fn a_ds64_chunk_has_room_for_what_it_says() {
    let sound = adm_file(&axml());
    let long = |sizes: usize, listed: u32| {
        let mut out = b"RF64\xFF\xFF\xFF\xFFWAVEds64".to_vec();
        out.extend((sizes as u32).to_le_bytes());
        let mut ds64 = (sound.len() as u64 + sizes as u64).to_le_bytes().to_vec();
        ds64.extend((4800u64 * 33).to_le_bytes());
        ds64.extend([0; 8]);
        ds64.extend(listed.to_le_bytes());
        ds64.resize(sizes, 0);
        out.extend(ds64);
        out.extend(&sound[12..]);
        found(&check_adm(Cursor::new(out)).unwrap())
    };
    assert_eq!(long(28, 0), []);
    assert_eq!(long(40, 1), []);
    assert_eq!(long(28, 1), [("audio.size", 1)]);
    // too short for its sizes: that of the file is then not known
    assert_eq!(long(16, 0), [("audio.size", 2)]);
}

/// The size of a chunk that says 0xFFFFFFFF is in the table of `ds64`.
#[test]
fn a_ds64_chunk_has_the_sizes_of_the_other_chunks() {
    let sound = adm_file(&axml());
    let file = |names: [&[u8; 4]; 2]| {
        let mut out = b"RF64\xFF\xFF\xFF\xFFWAVEds64\x34\0\0\0".to_vec();
        out.extend((sound.len() as u64 - 8 + 60).to_le_bytes());
        out.extend((4800u64 * 33).to_le_bytes());
        out.extend([0; 8]);
        out.extend(2u32.to_le_bytes());
        let mut rest = sound[12..].to_vec();
        for (name, listed) in [b"chna", b"axml"].into_iter().zip(names) {
            let at = rest.windows(4).rposition(|w| w == name).unwrap() + 4;
            let size = le(&rest[at..at + 4]) as u64;
            rest[at..at + 4].fill(0xFF);
            out.extend(listed);
            out.extend(size.to_le_bytes());
        }
        out.extend(rest);
        found(&check_adm(Cursor::new(out)).unwrap())
    };
    assert_eq!(file([b"chna", b"axml"]), []);
    let first = file([b"chna", b"none"]);
    assert!(first.contains(&("audio.size", 1)), "{first:?}");
}

/// Of two chunks of a kind the first is read, as in a CAF file.
#[test]
fn a_second_chunk_of_a_kind_is_an_error_and_is_not_read() {
    let after = |head: &[u8], more: &[u8; 4]| {
        let mut file = [head, &adm_file(&axml())[12..], more, b"\x04\0\0\0<a/>"].concat();
        let size = file.len() as u32 - 8;
        file[4..8].copy_from_slice(&size.to_le_bytes());
        found(&check_adm(Cursor::new(file)).unwrap())
    };
    for name in [b"fmt ", b"data", b"axml", b"chna"] {
        assert_eq!(after(b"RIFF\0\0\0\0WAVE", name), [("file.syntax", 1)]);
    }
    assert_eq!(after(b"RIFF\0\0\0\0WAVE", b"ds64"), []);
    // one that is not the first chunk has no say
    assert_eq!(after(b"RF64\0\0\0\0WAVE", b"ds64"), [("file.syntax", 1)]);
}

/// A comment and an instruction end where they do, however long they are.
#[test]
fn a_long_comment_ends_at_its_end() {
    let start = "<audioProgramme ";
    for (open, end) in [("<!--", "-->"), ("<?a ", "?>")] {
        for size in [0, 1, MAX_TAG - 8, MAX_TAG, 3 * MAX_TAG] {
            let body = "a>".repeat(size / 2);
            let more = format!("{open}{body}{end}{start}");
            assert_eq!(edited(start, &more), [], "{open} {size}");
        }
    }
    for comment in ["<!---->", "<!-- - -> ->- -->", "<!-- <a> & -->"] {
        assert_eq!(edited(start, &format!("{comment}{start}")), [], "{comment}");
    }
    let cut = edited(start, &format!("<!-- {start}"));
    // up to the next comment's end there is none
    assert_eq!(cut, [("file.syntax", 1)]);
    for other in ["<!ELEMENT a>", "<!-a-->", "<![CDATE[a]]>"] {
        assert_eq!(
            edited(start, &format!("{other}{start}")),
            [("file.syntax", 1)]
        );
    }
}

/// The text of a CDATA section is text like any other, and none of it is a
/// reference or a tag.
#[test]
fn a_cdata_section_is_text() {
    let label = "RC_Rts</speakerLabel>";
    for text in [
        "<![CDATA[RC_Rts]]>",
        "RC_<![CDATA[Rts]]>",
        "<![CDATA[RC_]]>Rt<![CDATA[]]>s",
        "\n <![CDATA[ RC_Rts ]]> ",
        "RC<!-- a -->_Rts",
    ] {
        assert_eq!(
            edited(label, &format!("{text}</speakerLabel>")),
            [],
            "{text}"
        );
    }
    // an `&` in it is one byte, and one that is a reference is as written
    let most = "&".repeat(MAX_TEXT);
    let full = format!("<![CDATA[{most}]]></speakerLabel>");
    assert_eq!(adm(&with(&axml(), label, &full)).bed[9], most);
    // a zero is in no XML, as a byte or as a reference
    for zero in ["\0", "&#0;", "&#x0;", "<![CDATA[\0]]>"] {
        let text = format!("RC_Rts{zero}</speakerLabel>");
        assert_eq!(edited(label, &text)[0], ("file.syntax", 1), "{zero:?}");
    }
    let plain = "<![CDATA[a&lt;<b>]]]]>";
    let report = adm(&with(&axml(), label, &format!("{plain}</speakerLabel>")));
    assert_eq!(found(&report), [("bed.not_712", 1)]);
    assert_eq!(report.bed[9], "a&lt;<b>]]");
    // outside the root element there is no text
    let text = format!("<![CDATA[a]]>{}", axml());
    assert_eq!(found(&adm(&text)), [("file.syntax", 1)]);
}

#[test]
fn white_space_around_a_value_has_no_limit_and_a_value_has() {
    let label = "RC_Rts</speakerLabel>";
    let wide = " \n".repeat(MAX_TEXT);
    let text = format!("{wide}RC_Rts{wide}</speakerLabel>");
    assert_eq!(edited(label, &text), []);
    let long = "x".repeat(MAX_TEXT + 1);
    let text = with(&axml(), label, &format!("{long}</speakerLabel>"));
    let why = refused(check_adm(Cursor::new(adm_file(&text))));
    assert!(why.contains("bytes of the text"), "{why}");
}

#[test]
fn an_attribute_of_another_namespace_is_none_of_the_model() {
    let object = "audioObjectID=\"AO_100b\"";
    for more in [
        "xmlns:start=\"urn:x\"",
        "x:start=\"never\"",
        "xml:lang=\"en\"",
    ] {
        assert_eq!(edited(object, &format!("{more} {object}")), [], "{more}");
        assert_eq!(edited(object, &format!("{object} {more}")), [], "{more}");
    }
    let twice = edited(object, &format!("{object} audioObjectID=\"AO_100c\""));
    assert_eq!(twice, [("file.syntax", 1)]);
}

/// Another object, of the two `named` of two packs of one channel each, on
/// columns 12 and 13; the two track UIDs lead to the channels `channels`.
fn two_packs(named: [u32; 2], channels: [u32; 2]) -> Vec<(&'static str, u64)> {
    let block = "<audioBlockFormat><position coordinate=\"azimuth\">0</position><position coordinate=\"elevation\">1</position></audioBlockFormat>";
    let packs: String = [2, 3]
        .map(|n| format!("<audioPackFormat audioPackFormatID=\"AP_0003100{n}\" typeLabel=\"0003\"><audioChannelFormatIDRef>AC_0003100{n}</audioChannelFormatIDRef></audioPackFormat>"))
        .concat();
    let chains = chain(3, "Objects", 2, 12, block) + &chain(3, "Objects", 3, 13, block);
    let refs = named.map(|n| format!("<audioPackFormatIDRef>AP_0003100{n}</audioPackFormatIDRef>"));
    let refs = refs.concat();
    let object = format!(
        "<audioObject audioObjectID=\"AO_100c\">{refs}<audioTrackUIDRef>ATU_00000012</audioTrackUIDRef><audioTrackUIDRef>ATU_00000013</audioTrackUIDRef></audioObject>"
    );
    let end = "</audioFormatExtended>";
    let text = with(&axml(), end, &format!("{object}{packs}{chains}{end}"));
    let names = "<audioObjectIDRef>AO_100b</audioObjectIDRef>";
    let mut text = with(
        &text,
        names,
        &format!("{names}<audioObjectIDRef>AO_100c</audioObjectIDRef>"),
    );
    let mut entries = chna();
    for (uid, channel) in [12u16, 13].into_iter().zip(channels) {
        let own = format!("AT_0003100{}_01", uid - 10);
        let track = format!("AT_0003100{channel}_01");
        let from = format!(
            "bitDepth=\"24\"><audioTrackFormatIDRef>{own}</audioTrackFormatIDRef><audioPackFormatIDRef>AP_0003100{}<",
            uid - 10
        );
        text = with(&text, &from, &from.replace(&own, &track));
        let pack = format!("AP_0003100{}", uid - 10);
        entries.push((uid, format!("ATU_{uid:08}"), track, pack));
    }
    found(&adm_of(13, &text, &entries))
}

/// The track UIDs of an object and the channels of all its packs are one to
/// one (BS.2127 clause 5.2.6.3).
#[test]
fn an_object_has_a_track_uid_for_each_channel_of_its_packs() {
    assert_eq!(two_packs([2, 3], [2, 3]), []);
    assert_eq!(two_packs([2, 3], [3, 2]), []);
    assert_eq!(two_packs([3, 2], [2, 3]), []);
    assert_eq!(two_packs([2, 3], [2, 2]), [("adm.chain", 1)]);
    // a pack that is there twice has audio of its own each time
    assert_eq!(two_packs([2, 2], [2, 2]), []);
    assert_eq!(two_packs([2, 2], [2, 3]), [("adm.chain", 1)]);
    // a silent one stands for the channel without audio
    let uid = "<audioTrackUIDRef>ATU_00000011</audioTrackUIDRef>";
    let text = with(
        &axml(),
        uid,
        "<audioTrackUIDRef>ATU_00000000</audioTrackUIDRef>",
    );
    assert_eq!(found(&adm(&text)), [("adm.unreached", 1)]);
}

/// The packs of a file are followed once, whatever refers to them, and what
/// they come to together has a limit.
#[test]
fn the_steps_through_the_packs_have_a_limit() {
    const CHANNELS: usize = 4096;
    let end = "</audioFormatExtended>";
    let file = |objects: usize, packs: &str| {
        let channels: String = (0..CHANNELS)
            .map(|n| format!("<audioChannelFormatIDRef>AC_{n}</audioChannelFormatIDRef>"))
            .collect();
        let packs = packs.replace('p', "<audioPackFormatIDRef>AP_9</audioPackFormatIDRef>");
        let objects: String = (0..objects)
            .map(|n| format!("<audioObject audioObjectID=\"AO_{n}\">{packs}</audioObject>"))
            .collect();
        let more = format!(
            "<audioPackFormat audioPackFormatID=\"AP_9\">{channels}</audioPackFormat>{objects}{end}"
        );
        check_adm(Cursor::new(adm_file(&with(&axml(), end, &more))))
    };
    // packs of one pack each, and an object of one of them each
    let nested = |count: usize| {
        let channels = "<audioChannelFormatIDRef>AC_1</audioChannelFormatIDRef>".repeat(CHANNELS);
        let more: String = (0..count)
            .map(|n| format!("<audioPackFormat audioPackFormatID=\"AP_{n}n\"><audioPackFormatIDRef>AP_9</audioPackFormatIDRef></audioPackFormat><audioObject audioObjectID=\"AO_{n}\"><audioPackFormatIDRef>AP_{n}n</audioPackFormatIDRef></audioObject>"))
            .collect();
        let more = format!(
            "<audioPackFormat audioPackFormatID=\"AP_9\">{channels}</audioPackFormat>{more}{end}"
        );
        check_adm(Cursor::new(adm_file(&with(&axml(), end, &more))))
    };
    let enough = MAX_STEPS / CHANNELS;
    assert!(nested(enough - 1).is_ok());
    assert!(refused(nested(enough)).contains("steps from the packs"));
    assert!(file(2 * enough, "p").is_ok());
    assert!(file(enough / 2 - 1, "pp").is_ok());
    assert!(refused(file(enough / 2, "pp")).contains("steps from the packs"));
}

/// An object without a duration has no end to hold to the audio, and a start.
#[test]
fn an_object_starts_before_the_end_of_the_audio() {
    let bed = "\"AO_1001\" start=\"00:00:00.00000\" duration=\"00:00:00.10000\"";
    let starts = |at: &str| edited(bed, &format!("\"AO_1001\" start=\"00:00:00.{at}\""));
    let beyond = [("event.beyond_end", 1)];
    assert_eq!(starts("20000"), beyond);
    assert_eq!(starts("10000"), beyond);
    assert_eq!(starts("09990"), []);
    // of one with a duration it is the end that is told, and its channels are
    let late = edited(
        bed,
        "\"AO_1001\" start=\"00:00:00.20000\" duration=\"00:00:00.10000\"",
    );
    assert_eq!(late, [("event.beyond_end", 11)]);
}

#[test]
fn a_time_in_samples_is_not_rounded() {
    let blocks = [
        block("00:00:00.00000S48000", "00:00:00.00001S48000"),
        block("00:00:00.00001S48000", "00:00:00.00001S48000"),
        block("00:00:00.00002S48000", "00:00:00.04798S48000"),
    ]
    .concat();
    let old = [
        block("00:00:00.00000", "00:00:00.02500"),
        block("00:00:00.02500", "00:00:00.05000"),
        block("00:00:00.07500", "00:00:00.02500"),
    ]
    .concat();
    let report = adm(&with(&axml(), &old, &blocks));
    assert_eq!((found(&report), report.rounded_ends), (vec![], 0));
}

/// Blocks without a start add up to a time no clock has.
#[test]
fn times_that_are_not_given_do_not_run_over() {
    let block = "<audioBlockFormat duration=\"9999:00:00\"><position coordinate=\"X\">0</position><position coordinate=\"Y\">1</position></audioBlockFormat>";
    let first = "<audioBlockFormat rtime=\"00:00:00.00000\"";
    let text = with(&axml(), first, &format!("{}{first}", block.repeat(400)));
    let report = adm(&text);
    assert!(report.count(Class::Error) > 0);
}

#[test]
fn coordinates_of_two_systems_are_no_position() {
    let first = "duration=\"00:00:00.02500\"><cartesian>1</cartesian><position coordinate=\"X\">0</position><position coordinate=\"Y\">1</position></audioBlockFormat><audioBlockFormat rtime=\"00:00:00.02500\"";
    for (one, other) in [("X", "elevation"), ("azimuth", "Y"), ("X", "azimuth")] {
        let mixed = with(first, "\"X\"", "\"one\"");
        let mixed = with(&mixed, "\"Y\"", &format!("\"{other}\""));
        let mixed = with(&mixed, "\"one\"", &format!("\"{one}\""));
        assert_eq!(edited(first, &mixed), [("object.no_position", 1)], "{one}");
    }
}

#[test]
fn what_of_adm_is_not_checked_is_refused() {
    let pack = "typeDefinition=\"Objects\"><audioChannelFormatIDRef>";
    let check = |text: &str| refused(check_adm(Cursor::new(adm_file(text))));
    for matrix in ["typeDefinition=\"Matrix\"", "typeLabel=\"0002\""] {
        let to = pack.replace("typeDefinition=\"Objects\"", matrix);
        assert!(check(&with(&axml(), pack, &to)).contains("Matrix"));
    }
    let other = "<a><audioProgramme audioProgrammeID=\"APR_1001\"/></a>";
    assert!(check(other).contains("no audioFormatExtended"));
}
