//! A decoder given sections of the units to come against one given none,
//! over every written stream: what no encoder writes -- channels nobody
//! codes, restarts in odd places, bypassed bits, noise shifted -- and streams
//! whose configuration or channels change. `crates/oadec-truehd/tests/sections.rs`
//! does the same over the fixtures and damaged copies of them.

use std::sync::Arc;

use oadec_bits::{CRC8_SUBSTREAM, CRC8_SUBSTREAM_INIT};
use oadec_synth::change::CHANGES;
use oadec_synth::recipe::{Made, PROBES, RECIPES};
use oadec_synth::signal::noise;
use oadec_synth::{Above, Coding, Family, Layout, Sixteen, UnitPlan};
use oadec_truehd::segment::{TERMINATOR, TERMINATOR_TAIL};
use oadec_truehd::{AccessUnit, Decoded, Decoder, MajorSync, OnConfigChange, Section, Unit};

fn framed(bytes: &[u8], offsets: &[usize]) -> Vec<Unit> {
    let ends = offsets.iter().skip(1).copied().chain([bytes.len()]);
    offsets
        .iter()
        .zip(ends)
        .map(|(&start, end)| Unit {
            offset: start as u64,
            bytes: bytes[start..end].to_vec(),
            has_major_sync: sync_of(&bytes[start..end]).is_some(),
            resynced: false,
            gap_before: None,
        })
        .collect()
}

fn sync_of(unit: &[u8]) -> Option<MajorSync> {
    AccessUnit::parse(unit, None).ok()?.0.major_sync
}

/// What a unit came to, as it prints: its samples, and what was said of them.
fn printed(d: &Decoded<'_>) -> String {
    let rows: Vec<&[i32]> = d.pcm.iter().map(|row| &row[..d.channels]).collect();
    format!(
        "{rows:?} {} {} {:?}",
        d.duplicate, d.concealed, d.output_delta
    )
}

/// What each unit came to, as it prints; the
/// counters and the timing last; and the units read from sections of at most
/// `cut` units, or up to the next major sync where that is nought.
fn came(
    units: &[Unit],
    presentation: usize,
    policy: OnConfigChange,
    conceal: bool,
    cut: Option<usize>,
) -> (Vec<String>, usize) {
    let sync = sync_of(&units[0].bytes).expect("a major sync");
    let mut decoder = Decoder::new(&sync, presentation).expect("the presentation");
    decoder.on_config_change(policy);
    let mut out = Vec::with_capacity(units.len() + 1);
    let mut read = 0;
    for (k, unit) in units.iter().enumerate() {
        if let Some(cut) = cut
            && unit.has_major_sync
            && decoder.wants_section()
        {
            let end = if cut == 0 {
                (k + 1..units.len())
                    .find(|&e| units[e].has_major_sync)
                    .unwrap_or(units.len())
            } else {
                (k + cut).min(units.len())
            };
            let run: Arc<[Unit]> = units[k..end].into();
            let spent = decoder.spent();
            if let Some(section) = Section::decode(run, presentation, spent) {
                decoder.give(section);
                read += end - k;
            }
        }
        let one = if conceal {
            match decoder.decode_following(&unit.bytes) {
                Ok(f) => format!("{} {:?} {:?}", printed(&f.decoded), f.fault, f.change),
                Err(e) => format!("{e}"),
            }
        } else {
            match decoder.decode(&unit.bytes) {
                Ok(d) => printed(&d),
                Err(e) => format!("{e}"),
            }
        };
        out.push(one);
    }
    out.push(format!("{:?}{:?}", decoder.stats(), decoder.timing()));
    (out, read)
}

/// Holds every decode of `units` with sections to the one without; gives
/// back how many units sections gave.
fn holds(what: &str, units: &[Unit]) -> usize {
    let sync = sync_of(&units[0].bytes).expect("a major sync");
    let mut read = 0;
    for p in (0..4).filter(|&p| Decoder::new(&sync, p).is_ok()) {
        for policy in [OnConfigChange::Continue, OnConfigChange::Stop] {
            for conceal in [true, false] {
                let (alone, _) = came(units, p, policy, conceal, None);
                for cut in [0, 1, 5, 10_000] {
                    let (given, n) = came(units, p, policy, conceal, Some(cut));
                    read += n;
                    if let Some(k) = (0..alone.len()).find(|&k| alone[k] != given[k]) {
                        panic!(
                            "{what}, presentation {p}, {policy:?}, conceal {conceal}, sections of \
                             {cut}: unit {k} of {} differs",
                            units.len()
                        );
                    }
                }
            }
        }
    }
    read
}

#[test]
fn every_written_stream_decodes_the_same_from_sections() {
    let mut read = 0;
    for recipe in RECIPES
        .iter()
        .chain(PROBES.iter().map(|probe| &probe.recipe))
    {
        let stream = recipe.make().stream().expect("the recipe writes");
        read += holds(recipe.name, &framed(&stream.bytes, &stream.unit_offsets));
    }
    assert!(read > 0, "no recipe gave a section");
}

#[test]
fn every_written_change_decodes_the_same_from_sections() {
    for change in CHANGES {
        let written = change.write().expect("the change writes");
        let read = holds(change.name, &framed(&written.bytes, &written.unit_offsets));
        assert!(read > 0, "{}: no section", change.name);
    }
}

/// `units` with the terminators of the last one's segments saying that its
/// last `n` samples are none of the stream's, and the segments' parity and
/// CRC made good again; and how many segments have one.
fn shortened(units: &mut [Unit], n: u16) -> usize {
    let mut config = None;
    for unit in units.iter() {
        config = Some(
            AccessUnit::parse(&unit.bytes, config.as_ref())
                .expect("the unit parses")
                .1,
        );
    }
    let unit = &mut units.last_mut().expect("a unit").bytes;
    let (au, _) = AccessUnit::parse(unit, config.as_ref()).expect("the unit parses");
    let mut ended = 0;
    for i in 0..au.directory.len() {
        let seg = &mut unit[au.segment_range(i)];
        // the terminator is 18 bits, the bit that says samples are left out
        // and 13 bits; a parity byte and a CRC byte follow
        let (data, check) = seg.split_at_mut(seg.len() - 2);
        let word = data.len() - 4;
        let stated = (TERMINATOR << 14) | u32::from(TERMINATOR_TAIL);
        if !au.directory[i].crc_present || data[word..] != stated.to_be_bytes() {
            continue;
        }
        ended += 1;
        let short = (TERMINATOR << 14) | (1 << 13) | u32::from(n);
        for (old, new) in data[word..].iter_mut().zip(short.to_be_bytes()) {
            check[0] ^= *old ^ new;
            *old = new;
        }
        check[1] = CRC8_SUBSTREAM.update_bytes(CRC8_SUBSTREAM_INIT, data);
    }
    ended
}

/// A stream whose last unit leaves samples out ends as many short from a
/// section, and so does one that goes on after it.
#[test]
fn samples_left_out_at_the_end_are_left_out_of_a_section() {
    let mut ended = 0;
    for recipe in RECIPES {
        let stream = recipe.make().stream().expect("the recipe writes");
        let mut units = framed(&stream.bytes, &stream.unit_offsets);
        let sync = sync_of(&units[0].bytes).expect("a major sync");
        let rows = |units: &[Unit]| {
            let mut decoder = Decoder::new(&sync, 0).expect("the presentation");
            for unit in units {
                decoder.decode(&unit.bytes).expect("a sound unit");
            }
            let stats = decoder.stats();
            assert_eq!(stats.segment_problems, 0, "{}", recipe.name);
            stats.samples
        };
        let whole = rows(&units);
        if shortened(&mut units, 7) == 0 {
            continue;
        }
        assert_eq!(rows(&units) + 7, whole, "{}", recipe.name);
        // once at the end of a section, and once in the middle of one that
        // goes on into the stream again
        units.extend(units.clone());
        assert_eq!(rows(&units) + 14, 2 * whole, "{}", recipe.name);
        assert!(holds(recipe.name, &units) > 0, "{}", recipe.name);
        ended += 1;
    }
    assert!(ended > 0, "no recipe ends with a terminator");
}

/// `units` units of an object presentation of 8 + `objects` channels.
fn objects(objects: usize, seed: u64, units: usize) -> Made {
    const SPA: usize = 40;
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
    Made {
        layout,
        plans: vec![plan; units],
        pcm: (0..channels as u64)
            .map(|ch| noise(units * SPA, 16, seed + ch))
            .collect(),
    }
}

/// The channels of the object presentation change at a major sync of one
/// configuration: no section goes across it, and one that begins there is
/// taken as its unit is decoded.
#[test]
fn a_change_of_the_channels_decodes_the_same_from_sections() {
    let part = |n: usize, seed: u64| {
        let stream = objects(n, seed, 24).stream().expect("it writes");
        framed(&stream.bytes, &stream.unit_offsets)
    };
    let (twelve, ten) = (part(4, 1), part(2, 101));
    let mut units = twelve.clone();
    units.extend(ten);
    assert!(Section::decode(twelve[..].into(), 3, None).is_some());
    assert!(Section::decode(units[..].into(), 3, None).is_none());
    // the presentation under it does not read what changes
    assert!(Section::decode(units[..].into(), 2, None).is_some());
    assert!(holds("twelve channels, then ten", &units) > 0);
}
