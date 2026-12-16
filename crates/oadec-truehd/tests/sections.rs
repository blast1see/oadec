//! A decode given sections of the units to come against the same decode
//! without: every fixture, fixtures laid end to end, and damaged copies of
//! the object stream, concealing and strict. Everything the decoder gives is
//! held to be the same: the samples, what each unit came to, the faults as
//! they read, the counters and the timing. A section is only ever a claim about the units
//! to come, so sections of other units, sections that end in the middle and
//! sections of a clean copy of a damaged stream are given too.

mod common;

use std::sync::Arc;

use common::{
    FIXTURES, Fnv, OBJECTS, SPLICES, break_framing, damage_framing, damage_substream, first_sync,
    fixture_units, presentations, restart_units, retime_restart, scramble_segment, splice,
};
use oadec_truehd::{AccessUnit, Decoded, Decoder, OnConfigChange, Repairer, Section, Unit};

/// The units of a stream as the extractor hands them out.
fn framed(units: &[Vec<u8>]) -> Vec<Unit> {
    let mut offset = 0;
    units
        .iter()
        .map(|bytes| {
            let unit = Unit {
                offset,
                bytes: bytes.clone(),
                has_major_sync: AccessUnit::parse(bytes, None)
                    .is_ok_and(|(au, _)| au.major_sync.is_some()),
                resynced: false,
                gap_before: None,
            };
            offset += bytes.len() as u64;
            unit
        })
        .collect()
}

/// How a stream is cut into sections.
#[derive(Debug, Clone, Copy)]
enum Cut {
    /// At the first major sync after this many units.
    AtSync(usize),
    /// After this many units, wherever that is.
    After(usize),
}

impl Cut {
    /// The end of the section that begins at unit `k`.
    fn end(self, units: &[Unit], k: usize) -> usize {
        match self {
            Self::AtSync(least) => (k + least..units.len())
                .find(|&e| units[e].has_major_sync)
                .unwrap_or(units.len()),
            Self::After(n) => (k + n).min(units.len()),
        }
    }
}

const CUTS: [Cut; 5] = [
    Cut::AtSync(1),
    Cut::AtSync(128),
    Cut::After(1),
    Cut::After(13),
    Cut::After(10_000),
];

/// What one decode came to: a hash of what each unit gave, and the counters
/// and the timing as they print at the end; and how many sections were made.
struct Came {
    outs: Vec<u64>,
    end: String,
    sections: usize,
}

fn decoded(h: &mut Fnv, d: &Decoded<'_>) {
    h.bytes(&[
        0,
        d.channels as u8,
        u8::from(d.duplicate),
        u8::from(d.concealed),
    ]);
    h.bytes(format!("{:?}", d.output_delta).as_bytes());
    for row in d.pcm {
        for v in &row[..d.channels] {
            h.bytes(&v.to_le_bytes());
        }
    }
}

/// What `decoder` gives for `unit`, hashed, and whether the decode ends.
fn hash(decoder: &mut Decoder, unit: &[u8], conceal: bool) -> (u64, bool) {
    let mut h = Fnv::new();
    let end = if conceal {
        match decoder.decode_following(unit) {
            Ok(f) => {
                decoded(&mut h, &f.decoded);
                h.bytes(format!("{:?} {:?}", f.fault, f.change).as_bytes());
                false
            }
            Err(e) => {
                h.bytes(format!("error {e}").as_bytes());
                !matches!(e, oadec_truehd::Error::PresentationGone { .. })
            }
        }
    } else {
        match decoder.decode(unit) {
            Ok(d) => decoded(&mut h, &d),
            Err(e) => h.bytes(format!("error {e}").as_bytes()),
        }
        h.bytes(format!("{:?}", decoder.config_change()).as_bytes());
        false
    };
    (h.0, end)
}

/// A decode of `units`, given sections of `read` -- the same units, or what
/// the test has the sections made of -- cut by `cut`; none where that is
/// `None`. Where `warm` is given, the first section opens in the memory of
/// one a decoder of it took ([`taken`]), as a decode on threads hands a
/// section the memory of one done with.
fn came(
    units: &[Unit],
    read: &[Unit],
    presentation: usize,
    policy: OnConfigChange,
    conceal: bool,
    cut: Option<Cut>,
    warm: Option<&[Unit]>,
) -> Came {
    let mut warm = warm.and_then(|units| taken(units, presentation));
    let bytes: Vec<Vec<u8>> = vec![units[0].bytes.clone()];
    let mut decoder = Decoder::new(&first_sync(&bytes), presentation).expect("the presentation");
    decoder.on_config_change(policy);
    let mut outs = Vec::with_capacity(units.len());
    let mut sections = 0;
    for (k, unit) in units.iter().enumerate() {
        if let Some(cut) = cut
            && decoder.wants_section()
            && read[k].has_major_sync
        {
            let run: Arc<[Unit]> = read[k..cut.end(read, k)].into();
            let spent = decoder.spent().or_else(|| warm.take());
            if let Some(section) = Section::decode(run, presentation, spent) {
                assert_eq!(section.offset(), read[k].offset);
                decoder.give(section);
                assert!(!decoder.wants_section());
                sections += 1;
            }
        }
        let (h, end) = hash(&mut decoder, &unit.bytes, conceal);
        outs.push(h);
        if end {
            break;
        }
    }
    Came {
        outs,
        end: format!(
            "{:?}\n{:?}\n{}",
            decoder.stats(),
            decoder.timing(),
            decoder.channels()
        ),
        sections,
    }
}

fn same(what: &str, alone: &Came, given: &Came) {
    assert_eq!(alone.outs.len(), given.outs.len(), "{what}: units");
    if let Some(k) = (0..alone.outs.len()).find(|&k| alone.outs[k] != given.outs[k]) {
        panic!("{what}: unit {k} differs with sections");
    }
    assert_eq!(alone.end, given.end, "{what}: counters and timing");
}

/// Every decode of `units` with sections of `read`, cut each way of `cuts`,
/// against the one without; gives back how many sections there were.
fn holds_cut(
    what: &str,
    units: &[Vec<u8>],
    read: &[Vec<u8>],
    policy: OnConfigChange,
    cuts: &[Cut],
) -> usize {
    let all = presentations(units);
    let (units, read) = (framed(units), framed(read));
    let mut sections = 0;
    for conceal in [true, false] {
        for &p in &all {
            let alone = came(&units, &read, p, policy, conceal, None, None);
            for &cut in cuts {
                let given = came(&units, &read, p, policy, conceal, Some(cut), None);
                same(
                    &format!("{what}, presentation {p}, conceal {conceal}, {cut:?}"),
                    &alone,
                    &given,
                );
                sections += given.sections;
            }
        }
    }
    sections
}

fn holds_reading(what: &str, units: &[Vec<u8>], read: &[Vec<u8>], policy: OnConfigChange) -> usize {
    holds_cut(what, units, read, policy, &CUTS)
}

fn holds(what: &str, units: &[Vec<u8>], policy: OnConfigChange) -> usize {
    holds_reading(what, units, units, policy)
}

#[test]
fn every_fixture_decodes_the_same_from_sections() {
    for name in FIXTURES {
        let sections = holds(name, &fixture_units(name, true), OnConfigChange::Stop);
        assert!(sections > 0, "{name} was given no section");
    }
}

#[test]
fn fixtures_end_to_end_decode_the_same_from_sections() {
    for (what, parts) in SPLICES {
        let (units, _) = splice(parts);
        for policy in [OnConfigChange::Continue, OnConfigChange::Stop] {
            assert!(holds(what, &units, policy) > 0, "{what}");
        }
    }
}

/// A sound stream cut at its major syncs is read whole from sections: a
/// section refused where it need not be costs only time, and no other test
/// would say so.
#[test]
fn a_sound_stream_is_all_sections() {
    let units = framed(&fixture_units(OBJECTS, true));
    let syncs = units.iter().filter(|u| u.has_major_sync).count();
    for p in 0..4 {
        for conceal in [true, false] {
            let cut = Some(Cut::AtSync(1));
            let given = came(&units, &units, p, OnConfigChange::Stop, conceal, cut, None);
            assert_eq!(given.sections, syncs, "presentation {p}");
        }
    }
}

/// The object stream cut short, for the damage done to it.
fn objects() -> Vec<Vec<u8>> {
    fixture_units(OBJECTS, true)[..400].to_vec()
}

/// Holds a damaged copy with sections made of what the decoder is given,
/// which a fault leaves to it, and of the units as they were, which it
/// leaves at the fault part of the way through a section.
fn holds_damaged(what: &str, units: &[Vec<u8>], clean: &[Vec<u8>]) {
    holds(what, units, OnConfigChange::Stop);
    let sections = holds_reading(
        &format!("{what}, sections of the clean stream"),
        units,
        clean,
        OnConfigChange::Stop,
    );
    assert!(sections > 0, "{what}");
}

#[test]
fn damaged_object_streams_decode_the_same_from_sections() {
    let clean = objects();
    for substream in 0..4 {
        let mut units = clean.clone();
        damage_substream(&mut units, 100, substream);
        damage_substream(&mut units, 101, substream);
        damage_substream(&mut units, 250, (substream + 1) % 4);
        holds_damaged(
            &format!("byte turned in substream {substream}"),
            &units,
            &clean,
        );
        let mut units = clean.clone();
        scramble_segment(&mut units, 120, substream);
        scramble_segment(&mut units, 300, 3 - substream);
        holds_damaged(&format!("segment {substream} scrambled"), &units, &clean);
    }
    let mut units = clean.clone();
    damage_framing(&mut units, 50);
    break_framing(&mut units, 200);
    holds_damaged("framing", &units, &clean);
}

/// Units of the object stream that hold four major syncs.
const FOUR_SYNCS: usize = 380;

/// A section from each major sync to the next, and one over all of them.
const FEW_CUTS: [Cut; 2] = [Cut::AtSync(1), Cut::After(10_000)];

/// `units` with `change` made to those with a major sync that `which` names
/// by their number, given where the directory begins, and every checksum it
/// reaches put right.
fn with_syncs(
    units: &[Vec<u8>],
    which: impl Fn(usize) -> bool,
    change: impl Fn(&mut [u8], usize),
) -> Vec<Vec<u8>> {
    let mut repairer = Repairer::new();
    let mut syncs = 0;
    let mut units = units.to_vec();
    for unit in &mut units {
        if let Ok((au, _)) = AccessUnit::parse(unit, None)
            && let Some(sync) = au.major_sync
        {
            if which(syncs) {
                change(unit, 4 + sync.len_bytes);
            }
            syncs += 1;
        }
        repairer.repair(unit);
    }
    assert!(syncs > 3, "{syncs} major syncs");
    units
}

/// A major sync that is sound and at odds with its stream, which no encoder
/// writes and damage seldom leaves: it gives a presentation other substreams,
/// the top one of its own left out among them (`substream_info`), or the
/// 16-channel one fewer of those under it (`extended_substream_info`). A
/// decoder goes on with the substreams it began with where only the second
/// differs, so a section that begins at another major sync may have read
/// others than it would.
#[test]
fn major_syncs_with_other_substreams_decode_the_same_from_sections() {
    // four bytes of the unit's header, then bytes 16 and 17 of the major sync
    const EXTENDED: (usize, std::ops::Range<u8>) = (4 + 16, 0..2);
    const INFO: (usize, std::ops::Range<u8>) = (4 + 17, 2..8);
    for (name, fields) in [
        ("truehd-51-88k.thd", &[INFO][..]),
        (OBJECTS, &[EXTENDED, INFO]),
    ] {
        let mut units = fixture_units(name, true);
        units.truncate(FOUR_SYNCS);
        for (at, bit) in fields
            .iter()
            .flat_map(|(at, bits)| bits.clone().map(|bit| (*at, bit)))
        {
            let turned = |unit: &mut [u8], _: usize| unit[at] ^= 1 << bit;
            for (which, units) in [
                ("every", with_syncs(&units, |_| true, turned)),
                ("the first", with_syncs(&units, |n| n == 0, turned)),
                ("the second", with_syncs(&units, |n| n == 1, turned)),
                ("all from the third", with_syncs(&units, |n| n >= 2, turned)),
            ] {
                for policy in [OnConfigChange::Continue, OnConfigChange::Stop] {
                    let what = format!("{name}: byte {at} bit {bit} of {which}, {policy:?}");
                    holds_cut(&what, &units, &units, policy, &FEW_CUTS);
                }
            }
        }
    }
}

/// The same major syncs where the first section opens in the memory of one
/// made of the sound stream before them. A section in new memory and one in
/// spent memory are refused alike: the memory of the one before holds a
/// presentation that read its top substream.
#[test]
fn major_syncs_with_other_substreams_decode_the_same_from_sections_in_spent_memory() {
    // four bytes of the unit's header, then byte 17 of the major sync
    const INFO: usize = 4 + 17;
    for name in ["truehd-51-88k.thd", OBJECTS] {
        let mut sound = fixture_units(name, true);
        sound.truncate(FOUR_SYNCS);
        let mut sections = 0;
        let mut refused = 0;
        // one bit, and two at once of those that give the presentations
        let masks = (2..8)
            .map(|bit| 1 << bit)
            .chain([0x30, 0x50, 0x90, 0x60, 0xa0, 0xc0]);
        for mask in masks {
            let turned = |unit: &mut [u8], _: usize| unit[INFO] ^= mask;
            for (which, units) in [
                ("every", with_syncs(&sound, |_| true, turned)),
                ("the first", with_syncs(&sound, |n| n == 0, turned)),
            ] {
                refused +=
                    refused_alike(&format!("{name}: {mask:#04x} of {which}"), &units, &sound);
                for policy in [OnConfigChange::Continue, OnConfigChange::Stop] {
                    let what = format!("{name}: {mask:#04x} of {which}, {policy:?}, spent memory");
                    sections += holds_in_spent(&what, &units, &sound, policy);
                }
            }
        }
        assert!(sections > 0, "{name}: no section opened in spent memory");
        assert!(refused > 0, "{name}: no section refused");
    }
}

/// The first section of `units`, in new memory and in the memory of a
/// section of `sound` a decoder took: refused alike, made alike. Gives back
/// how many presentations were refused.
fn refused_alike(what: &str, units: &[Vec<u8>], sound: &[Vec<u8>]) -> usize {
    let (units, sound) = (framed(units), framed(sound));
    let end = Cut::AtSync(1).end(&units, 0);
    let mut refused = 0;
    for p in presentations(&[units[0].bytes.clone()]) {
        let Some(warm) = taken(&sound, p) else {
            continue;
        };
        let new = Section::decode(units[..end].into(), p, None).is_some();
        let spent = Section::decode(units[..end].into(), p, Some(warm)).is_some();
        assert_eq!(new, spent, "{what}, presentation {p}: made in new memory");
        refused += usize::from(!new);
    }
    refused
}

/// The memory of a section of the first major sync of `units` to the next,
/// done with by a decoder that took it: what the decoder left in it, as a
/// decode on threads has it, and none of what made it.
fn taken(units: &[Unit], presentation: usize) -> Option<Box<Section>> {
    let first = Cut::AtSync(1).end(units, 0);
    let second = Cut::AtSync(1).end(units, first);
    let bytes = vec![units[0].bytes.clone()];
    let mut decoder = Decoder::new(&first_sync(&bytes), presentation).ok()?;
    decoder.give(Section::decode(units[..first].into(), presentation, None)?);
    for unit in &units[..first] {
        decoder.decode(&unit.bytes).ok()?;
    }
    decoder.give(Section::decode(
        units[first..second].into(),
        presentation,
        None,
    )?);
    decoder.spent()
}

/// Every decode of `units` with sections cut each way of [`FEW_CUTS`], the
/// first of them in the memory of a section of `sound` a decoder took,
/// against the one without; gives back how many sections there were.
fn holds_in_spent(
    what: &str,
    units: &[Vec<u8>],
    sound: &[Vec<u8>],
    policy: OnConfigChange,
) -> usize {
    let all = presentations(units);
    let (units, sound) = (framed(units), framed(sound));
    let mut sections = 0;
    for conceal in [true, false] {
        for &p in &all {
            let alone = came(&units, &units, p, policy, conceal, None, None);
            for &cut in &FEW_CUTS {
                let given = came(&units, &units, p, policy, conceal, Some(cut), Some(&sound));
                same(
                    &format!("{what}, presentation {p}, conceal {conceal}, {cut:?}"),
                    &alone,
                    &given,
                );
                sections += given.sections;
            }
        }
    }
    sections
}

/// A directory entry that says its segment has no restart header, where it
/// opens with one (`restart_nonexistent`): the decoder skips the substream
/// until one is announced, and a section cannot know from when on.
#[test]
fn a_restart_header_the_directory_denies_decodes_the_same_from_sections() {
    let units = fixture_units(OBJECTS, true)[..FOUR_SYNCS].to_vec();
    for substream in 0..4 {
        let denied = |unit: &mut [u8], at: usize| unit[at + 2 * substream] ^= 0x40;
        for (which, units) in [
            ("the first", with_syncs(&units, |n| n == 0, denied)),
            ("the third", with_syncs(&units, |n| n == 2, denied)),
            ("every", with_syncs(&units, |_| true, denied)),
        ] {
            let what = format!("restart of substream {substream} denied at {which}");
            holds_cut(&what, &units, &units, OnConfigChange::Stop, &FEW_CUTS);
        }
    }
}

/// Bytes turned all over the object stream, by a fixed draw.
#[test]
fn bytes_turned_anywhere_decode_the_same_from_sections() {
    let clean = objects()[..300].to_vec();
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut draw = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for trial in 0..8 {
        let mut units = clean.clone();
        for _ in 0..[1, 3, 12][trial % 3] {
            let k = 1 + draw(units.len() - 1);
            let at = draw(units[k].len());
            units[k][at] ^= 1 << draw(8);
        }
        holds_damaged(&format!("trial {trial}"), &units, &clean);
    }
}

/// Restart headers of one unit that tell different times: the jump is
/// judged at the first of them, the one of the lowest substream, before the
/// top one's.
#[test]
fn restart_headers_that_disagree_decode_the_same_from_sections() {
    let clean = objects();
    let restarts = restart_units(&clean);
    assert!(restarts.len() >= 2, "units that restart: {restarts:?}");
    for (what, substream) in [("lowest", 0), ("top", 3)] {
        let mut units = clean.clone();
        retime_restart(&mut units, restarts[0], substream, 40);
        retime_restart(&mut units, restarts[1], substream, 0x1000);
        holds_damaged(&format!("{what} substream retimed"), &units, &clean);
    }
}

/// The units a player or a damaged file may hand over in place of the
/// stream: units dropped, repeated and cut short, units of further on and
/// back, and units of another stream between.
#[test]
fn units_dropped_repeated_cut_and_moved_decode_the_same_from_sections() {
    let clean = objects();
    let other = fixture_units("truehd-51-88k.thd", true);
    let put = |units: &mut Vec<Vec<u8>>, at: usize, more: &[Vec<u8>]| {
        let tail = units.split_off(at);
        units.extend_from_slice(more);
        units.extend(tail);
    };
    let mut cases = Vec::new();
    let mut units = clean.clone();
    units.remove(60);
    units.drain(150..160);
    cases.push(("units dropped", units));
    let mut units = clean.clone();
    let again = units[80].clone();
    units.insert(81, again);
    let run = units[200..210].to_vec();
    put(&mut units, 210, &run);
    cases.push(("units repeated", units));
    let mut units = clean.clone();
    let half = units[90].len() / 2;
    units[90].truncate(half);
    let most = units[91].len() - 3;
    units[91].truncate(most);
    units[250].truncate(5);
    cases.push(("units cut short", units));
    let mut units = clean.clone();
    put(&mut units, 100, &clean[300..320]);
    put(&mut units, 250, &clean[20..30]);
    cases.push(("units of further on and back", units));
    let mut units = clean.clone();
    put(&mut units, 120, &other[..30]);
    cases.push(("units of another stream between", units));
    // whose major syncs a decoder of this stream does not know
    let dvd = fixture_units("mlp-51-96k.mlp", true);
    let mut units = clean.clone();
    put(&mut units, 120, &dvd[..30]);
    cases.push(("units of a DVD-Audio stream between", units));
    for (what, units) in &cases {
        for policy in [OnConfigChange::Continue, OnConfigChange::Stop] {
            holds(what, units, policy);
        }
        // sections of the clean stream, where it has a unit at that place
        let n = units.len().min(clean.len());
        holds_reading(what, &units[..n], &clean[..n], OnConfigChange::Continue);
    }
}

/// The same units flagged as duplicates at a seamless branch are dropped,
/// or kept where asked, whoever read them.
#[test]
fn a_repeated_unit_is_the_same_duplicate_in_a_section() {
    let clean = objects();
    let restarts = restart_units(&clean);
    for keep in [false, true] {
        for &at in &restarts[..2] {
            let mut units = clean.clone();
            units.insert(at + 1, clean[at].clone());
            let units = framed(&units);
            let sync = first_sync(&clean);
            let mut alone = Decoder::new(&sync, 3).expect("the presentation");
            let mut given = Decoder::new(&sync, 3).expect("the presentation");
            alone.keep_duplicates(keep);
            given.keep_duplicates(keep);
            for (k, unit) in units.iter().enumerate() {
                if given.wants_section()
                    && unit.has_major_sync
                    && let Some(section) = Section::decode(
                        units[k..Cut::AtSync(1).end(&units, k)].into(),
                        3,
                        given.spent(),
                    )
                {
                    given.give(section);
                }
                assert_eq!(
                    hash(&mut alone, &unit.bytes, true),
                    hash(&mut given, &unit.bytes, true),
                    "keep {keep}, repeated {at}: unit {k}"
                );
            }
            assert_eq!(
                format!("{:?}", alone.stats()),
                format!("{:?}", given.stats())
            );
        }
    }
}

/// Sections that are not of the units to come change nothing: of another
/// presentation, of another place, of another stream, and given while one is
/// in hand.
#[test]
fn a_section_of_other_units_changes_nothing() {
    let clean = objects();
    let units = framed(&clean);
    let other = framed(&fixture_units("truehd-51-88k.thd", true));
    let restarts = restart_units(&clean);
    let of = |units: &[Unit], from: usize, p: usize| {
        Section::decode(units[from..Cut::AtSync(1).end(units, from)].into(), p, None)
            .expect("a section")
    };
    let sync = first_sync(&clean);
    let mut alone = Decoder::new(&sync, 3).expect("the presentation");
    let want: Vec<_> = clean.iter().map(|u| hash(&mut alone, u, true)).collect();
    type Made<'a> = Box<dyn Fn(usize) -> Box<Section> + 'a>;
    let cases: Vec<(&str, Made<'_>)> = vec![
        ("another presentation", Box::new(|k| of(&units, k, 2))),
        ("another place", Box::new(|_| of(&units, restarts[1], 3))),
        ("another stream", Box::new(|_| of(&other, 0, 1))),
    ];
    for (what, section) in cases {
        for at in [0, 1, restarts[0], restarts[0] + 5] {
            let mut decoder = Decoder::new(&sync, 3).expect("the presentation");
            for (k, unit) in clean.iter().enumerate() {
                if k == 0 {
                    decoder.give(of(&units, 0, 3));
                }
                if k == at && (what != "another presentation" || units[k].has_major_sync) {
                    decoder.give(section(k));
                }
                assert_eq!(
                    hash(&mut decoder, unit, true),
                    want[k],
                    "{what}, given at {at}: unit {k}"
                );
            }
            assert_eq!(
                format!("{:?}{:?}", decoder.stats(), decoder.timing()),
                format!("{:?}{:?}", alone.stats(), alone.timing()),
                "{what}, {at}"
            );
        }
    }
}

/// What is not a run of sound units that opens with a major sync has no
/// section.
#[test]
fn units_that_do_not_stand_alone_have_no_section() {
    let clean = objects();
    let restarts = restart_units(&clean);
    let end = restarts[0];
    let made = |units: &[Vec<u8>], p: usize| Section::decode(framed(units).into(), p, None);
    assert!(made(&clean[..end], 3).is_some());
    assert!(made(&[], 3).is_none(), "no unit");
    assert!(made(&clean[1..end], 3).is_none(), "no major sync");
    assert!(made(&clean[..end], 4).is_none(), "no such presentation");
    let mut units = clean[..end].to_vec();
    damage_substream(&mut units, 5, 3);
    assert!(made(&units, 3).is_none(), "a fault in its top substream");
    assert!(
        made(&units, 2).is_some(),
        "a fault it does not read is no fault of it"
    );
    let mut units = clean[..end].to_vec();
    units.extend_from_slice(&fixture_units("truehd-51-88k.thd", true)[..10]);
    assert!(made(&units, 3).is_none(), "another configuration");
    // memory of a section of another presentation is not taken, and that of
    // a refused one is not missed
    let spent = made(&clean[..end], 2);
    let again = Section::decode(framed(&clean[..end]).into(), 3, spent).expect("a section");
    assert_eq!(again.offset(), 0);
    // a section of another presentation is put away at once, and this one
    // is of the presentation it was asked for
    let mut decoder = Decoder::new(&first_sync(&clean), 3).expect("the presentation");
    decoder.give(made(&clean[..end], 2).expect("a section"));
    assert!(decoder.wants_section(), "presentation 2 given to 3");
    decoder.give(again);
    assert!(!decoder.wants_section(), "presentation 3 given to 3");
}

/// A copy of a decoder made in the middle of a section carries on as the
/// decoder would have.
#[test]
fn a_copy_made_in_a_section_decodes_on() {
    let clean = objects();
    let units = framed(&clean);
    let sync = first_sync(&clean);
    let mut alone = Decoder::new(&sync, 3).expect("the presentation");
    let want: Vec<_> = clean.iter().map(|u| hash(&mut alone, u, true)).collect();
    for at in [1, 37, 200] {
        let mut decoder = Decoder::new(&sync, 3).expect("the presentation");
        decoder.give(Section::decode(units[..300].into(), 3, None).expect("a section"));
        for unit in &clean[..at] {
            hash(&mut decoder, unit, true);
        }
        let mut copy = decoder.clone();
        for (k, unit) in clean.iter().enumerate().skip(at) {
            assert_eq!(hash(&mut copy, unit, true), want[k], "copy at {at}: {k}");
            assert_eq!(hash(&mut decoder, unit, true), want[k], "at {at}: {k}");
        }
        assert_eq!(
            format!("{:?}", copy.stats()),
            format!("{:?}", alone.stats())
        );
    }
}
