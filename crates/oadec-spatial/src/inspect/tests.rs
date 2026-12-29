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
    let ids: String = (12..612).map(|id| format!("      - ID: {id}\n")).collect();
    let many: String = (12..612).map(|id| event(id, 0)).collect();
    let why = check(&format!("{HEADER}{ids}"), &format!("{METADATA}{many}"));
    assert!(why.contains("bytes of the fields"), "{why}");
    // the switches of `active`, and the events after a later one
    let flips: String = (0..=MAX_KEPT)
        .map(|n| {
            format!(
                "  - ID: 10\n    samplePos: 2000\n    active: {}\n",
                n % 2 == 1
            )
        })
        .collect();
    assert!(check(HEADER, &format!("{METADATA}{flips}")).contains("change active"));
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
    for name in ["../s.atmos.metadata", whole.to_str().unwrap(), "''", "."] {
        assert!(refused(inner(name)).contains("not in its folder"), "{name}");
    }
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
    assert_eq!(lone, [("adm.chain", 2)], "the object and its track UID");
    let from = "<audioProgramme audioProgrammeID=\"APR_1001\"><audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>";
    assert_eq!(edited(from, ""), [("adm.chain", 1)]);
}

#[test]
fn a_track_uid_leads_to_a_channel_of_its_object() {
    // no track format, no stream format, no channel format on the way
    for (from, to) in [
        (
            "<audioTrackFormatIDRef>AT_00031001_01</audioTrackFormatIDRef><audioPack",
            "<audioPack",
        ),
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
    assert_eq!(less, [("adm.chain", 2)]);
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
        [("column.missing", 1), ("column.extra", 1)]
    );
    assert_eq!(
        of(&|e| e[10].0 = 12),
        [("column.missing", 1), ("column.extra", 1)]
    );
    assert_eq!(
        of(&|e| e[10].0 = 10),
        [("column.extra", 1), ("column.shared", 1)]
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
            ("column.extra", 1),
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
