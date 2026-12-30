//! Files that are damaged, cut or made to do harm, by the classes of the
//! table in `docs/mp4.md`: what is refused before the first byte of sound,
//! what ends a track behind it, and that nothing takes long or much memory.

mod common;
mod harness;

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use common::*;
use harness::{Told, fault, open, read, refused};
use oadec_mp4::{AnomalyKind, Demux, Error, Fault, Unsupported, limits};

/// A track of seven access units, two to a chunk.
fn trak() -> Trak {
    Trak::new(1, b"mlpa", &sizes(&units()), 2)
}

fn media() -> Vec<u8> {
    units().concat()
}

/// A file of one track, changed.
fn with(change: impl Fn(&mut Trak)) -> Vec<u8> {
    let mut trak = trak();
    change(&mut trak);
    first(&[trak], &[], &media())
}

/// Why track 1 of `file` is in the list and cannot be read.
fn unsupported(file: &[u8]) -> Unsupported {
    match open(file, 1).unwrap_err() {
        Error::Unsupported { track: 1, why } => why,
        other => panic!("{other}"),
    }
}

/// The fault that ends a track for good, and what was read before it.
fn stops(file: &[u8], id: u32) -> (Fault, Vec<u8>) {
    let told = open(file, id);
    let told = told.unwrap_or_else(|e| panic!("it does not open: {e}"));
    assert!(!told.clean);
    let Some(Error::Damaged {
        fault,
        resumes: false,
        ..
    }) = told.errors.last()
    else {
        panic!("{:?}", told.errors);
    };
    (*fault, told.bytes)
}

/// A file with nothing in its tables and one fragment.
fn fragmented(trafs: impl Fn(i64) -> Vec<Vec<u8>>, media: &[u8]) -> Vec<u8> {
    let init = first(
        &[Trak::new(1, b"mlpa", &[], 1)],
        &mvex(&[[1, 1, 40, 0]]),
        &[],
    );
    [init, fragment(trafs, media)].concat()
}

/// The content of a `traf` that is sound.
fn traf(base: i64) -> Vec<u8> {
    let run = trun(&sizes(&units()), Some(0), base);
    [tfhd(1, FROM_MOOF, &[]), run].concat()
}

// 1: box headers

#[test]
fn a_size_that_is_none_is_refused_before_the_sound_and_ends_it_behind() {
    let sound = with(|_| ());
    let bad = [
        (sized(b"free", 3, &[0; 40]), Fault::Size),
        (sized(b"free", 7, &[0; 40]), Fault::Size),
        (large(b"free", 8, &[0; 40]), Fault::Size),
        (large(b"free", 15, &[0; 40]), Fault::Size),
        (sized(b"uuid", 16, &[0; 40]), Fault::Size),
        // to the end of the file, which only media data may go on to
        (sized(b"free", 0, &[0; 40]), Fault::Size),
        (large(b"free", u64::MAX, &[0; 40]), Fault::PastParent),
    ];
    for (bad, why) in &bad {
        let at = ftyp().len() as u64;
        let before = [&ftyp()[..], bad, &sound[ftyp().len()..]].concat();
        let Error::Damaged { offset, fault, .. } = refused(&before) else {
            panic!("not damage");
        };
        assert_eq!((offset, fault), (at, *why));
        // in `moov`, by which box it is in and at any level
        for change in [
            |t: &mut Trak, bad: &[u8]| t.in_trak = bad.to_vec(),
            |t: &mut Trak, bad: &[u8]| t.in_mdia = bad.to_vec(),
            |t: &mut Trak, bad: &[u8]| t.in_stbl = bad.to_vec(),
        ] {
            assert_eq!(fault_of(&with(|trak| change(trak, bad))), *why);
        }
        // behind the last sample the tables have said that the track is whole
        let behind = read(&[&sound[..], bad].concat(), 1);
        assert_eq!(behind.faults(), []);
        assert_eq!(behind.bytes, media());
        let tail = behind.summary.tail.expect("the file is not");
        assert_eq!(harness::fault(&tail), *why);
        // where fragments may follow, nothing has
        let file = [fragmented(|b| vec![traf(b)], &media()), bad.clone()].concat();
        assert_eq!(stops(&file, 1), (*why, media()));
    }
}

fn fault_of(file: &[u8]) -> Fault {
    fault(&refused(file))
}

#[test]
fn a_box_ends_before_the_one_it_is_in() {
    let long = with(|trak| trak.in_stbl = sized(b"free", 9, &[]));
    assert_eq!(fault_of(&long), Fault::PastParent);
    // and a header that does not fit
    let short = with(|trak| trak.in_stbl = vec![0, 0, 0]);
    assert_eq!(fault_of(&short), Fault::PastParent);
    // each of the boxes that is read, ending before its fields
    let short: [fn(&mut Trak); 10] = [
        |t| t.tkhd = full(b"tkhd", 0, 0, &[0; 11]),
        |t| t.mdhd = full(b"mdhd", 0, 0, &[0; 17]),
        |t| t.hdlr = full(b"hdlr", 0, 0, &[0; 19]),
        |t| t.stsd = full(b"stsd", 0, 0, &[0; 3]),
        |t| t.stts = full(b"stts", 0, 0, &[0; 3]),
        |t| t.stsc = full(b"stsc", 0, 0, &[0; 3]),
        |t| t.sizes = full(b"stsz", 0, 0, &[0; 7]),
        |t| t.sizes = full(b"stz2", 0, 0, &[0; 7]),
        |t| t.dinf = bx(b"dinf", &full(b"dref", 0, 0, &[0; 3])),
        |t| t.edts = bx(b"edts", &full(b"elst", 0, 0, &[0; 3])),
    ];
    for (i, change) in short.into_iter().enumerate() {
        assert_eq!(fault_of(&with(change)), Fault::Short, "{i}");
    }
    let trex = bx(b"mvex", &full(b"trex", 0, 0, &[0; 19]));
    assert_eq!(fault_of(&first(&[trak()], &trex, &[])), Fault::Short);
}

// 2: nesting

#[test]
fn boxes_in_boxes_to_any_depth_are_passed_over_or_refused() {
    for kind in [b"moov", b"trak", b"mdia", b"stbl", b"udta", b"meta"] {
        // 10 000 of them, each in the one before
        let deep: Vec<u8> = (1..=10_000u32)
            .rev()
            .flat_map(|left| sized(kind, left * 8, &[]))
            .collect();
        // one that belongs there is there twice; any other is not looked into
        let told = open(&with(|trak| trak.in_mdia = deep.clone()), 1);
        assert_eq!(told.unwrap().bytes, media());
        let told = open(&with(|trak| trak.in_trak = deep.clone()), 1);
        match kind {
            b"mdia" => assert!(matches!(
                told,
                Err(Error::Unsupported {
                    why: Unsupported::Repeated,
                    ..
                })
            )),
            _ => assert_eq!(told.unwrap().bytes, media()),
        }
        let file = [ftyp(), deep].concat();
        match kind {
            b"moov" => assert!(Demux::probe(&file[..]).unwrap().tracks().is_empty()),
            _ => assert_eq!(fault_of(&file), Fault::NoMovie),
        }
    }
    let deep: Vec<u8> = (1..=10_000u32)
        .rev()
        .flat_map(|left| sized(b"trak", left * 8, &[]))
        .collect();
    assert_eq!(fault_of(&first(&[trak()], &deep, &media())), Fault::TrackId);
}

// 3: numbers at the edge of their range

#[test]
fn numbers_that_run_over_are_damage() {
    let huge = |kind: &[u8; 4], count: u32| full(kind, 0, 0, &words(&[count, 0, 0]));
    // counts whose tables are, in 32 bits, as long as the box
    for count in [0x4000_0001, 0x2000_0001, u32::MAX] {
        for kind in [b"stts", b"stsc", b"stco", b"co64"] {
            let file = with(|trak| trak.in_stbl = huge(kind, count));
            assert_eq!(fault_of(&file), Fault::Count, "{kind:?}");
        }
        let sizes = with(|trak| trak.sizes = full(b"stsz", 0, 0, &words(&[0, count, 0])));
        assert_eq!(fault_of(&sizes), Fault::Count);
        for bits in [4, 8, 16] {
            let of = words(&[bits, count, 0]);
            let sizes = with(|trak| trak.sizes = full(b"stz2", 0, 0, &of));
            assert_eq!(fault_of(&sizes), Fault::Count);
        }
        let file = with(|trak| trak.edts = bx(b"edts", &huge(b"elst", count)));
        assert_eq!(fault_of(&file), Fault::Count);
    }
    // samples in chunks: 2^32 - 1 to each
    let many = with(|trak| trak.stsc = table(b"stsc", 1, &[1, u32::MAX, 1]));
    assert_eq!(fault(&open(&many, 1).unwrap_err()), Fault::SampleTables);
    // places
    for place in [u64::MAX, u64::MAX - 4, u64::MAX - 40] {
        let mut trak = trak();
        trak.long = true;
        let base = first(&[trak.clone()], &[], &[]).len() as u64;
        trak.offsets[2] = place.wrapping_sub(base);
        let told = read(&first(&[trak], &[], &media()), 1);
        let why = told.errors.last().unwrap();
        assert!(matches!(
            why,
            Error::Cut { .. }
                | Error::Damaged {
                    fault: Fault::OutsideMedia,
                    ..
                }
        ));
        assert_eq!(told.bytes, units()[..4].concat());
    }
    let first_unit = sizes(&units())[0];
    for (head, run) in [
        (
            tfhd(1, FROM_MOOF, &[]),
            trun(&[first_unit], Some(i64::from(i32::MIN)), 0),
        ),
        (
            tfhd(1, 1, &u64::MAX.to_be_bytes()),
            trun(&[first_unit], Some(1), 0),
        ),
        (
            tfhd(1, 1, &(u64::MAX - 2).to_be_bytes()),
            trun(&[first_unit], None, 0),
        ),
    ] {
        let file = fragmented(|_| vec![[&head[..], &run].concat()], &media());
        assert_eq!(stops(&file, 1), (Fault::OutsideMedia, vec![]));
    }
}

// 4: tables that contradict each other

#[test]
fn tables_that_contradict_each_other_are_refused() {
    let of_chunks = |runs: &[u32]| with(|t| t.stsc = table(b"stsc", runs.len() / 3, runs));
    let bad = [
        of_chunks(&[0, 2, 1, 4, 1, 1]),
        of_chunks(&[2, 2, 1, 4, 1, 1]),
        of_chunks(&[1, 2, 1, 4, 1, 1, 3, 1, 1]),
        of_chunks(&[1, 2, 1, 1, 2, 1]),
        // as many samples as there are sizes, but one chunk begins twice
        of_chunks(&[1, 2, 1, 4, 1, 1, 4, 1, 1]),
        of_chunks(&[1, 2, 1, 5, 1, 1]),
        of_chunks(&[1, 0, 1, 4, 7, 1]),
        of_chunks(&[1, 2, 0, 4, 1, 1]),
        of_chunks(&[1, 2, 1, 4, 1, 2]),
        // eight samples, six, and none for seven sizes
        of_chunks(&[1, 2, 1]),
        of_chunks(&[1, 1, 1, 3, 2, 1]),
        of_chunks(&[]),
        with(|t| t.sizes = stsz(&[40; 100])),
        with(|t| t.sizes = stsz(&[])),
        with(|t| t.sizes = full(b"stsz", 0, 0, &words(&[128, u32::MAX]))),
        with(|t| t.offsets.truncate(3)),
        with(|t| t.offsets.clear()),
        with(|t| t.offsets.push(9)),
    ];
    for (i, file) in bad.iter().enumerate() {
        let error = open(file, 1).unwrap_err();
        assert_eq!(fault(&error), Fault::SampleTables, "{i}");
    }
    for bits in [0, 1, 7, 12, 32] {
        let file = with(|t| t.sizes = full(b"stz2", 0, 0, &words(&[bits, 0])));
        assert_eq!(fault_of(&file), Fault::SampleTables);
    }
    // a table that is longer than it says
    let file = with(|t| t.stts = full(b"stts", 0, 0, &words(&[1, 7, 40, 0])));
    assert_eq!(fault_of(&file), Fault::Count);
}

#[test]
fn a_box_that_is_there_twice_refuses_its_track_or_the_file() {
    // even where both say the same
    let twice: [fn(&mut Trak); 13] = [
        |t| t.in_trak = tkhd(1),
        |t| t.in_trak = bx(b"mdia", &[]),
        |t| t.edts = [bx(b"edts", &[]), bx(b"edts", &[])].concat(),
        |t| t.edts = bx(b"edts", &table(b"elst", 0, &[]).repeat(2)),
        |t| t.in_mdia = mdhd(48_000),
        |t| t.in_mdia = hdlr(b"soun", b""),
        |t| t.in_mdia = bx(b"minf", &[]),
        |t| t.in_mdia = full(b"elng", 0, 0, b"en\0").repeat(2),
        |t| t.dinf = dinf(1).repeat(2),
        |t| t.in_stbl = t.stsd.clone(),
        |t| t.in_stbl = t.stts.clone(),
        |t| t.in_stbl = t.stsc.clone(),
        |t| t.in_stbl = full(b"stz2", 0, 0, &words(&[8, 0])),
    ];
    for (i, change) in twice.into_iter().enumerate() {
        assert_eq!(unsupported(&with(change)), Unsupported::Repeated, "{i}");
    }
    let both = with(|t| t.in_stbl = table(b"co64", 0, &[]));
    assert_eq!(unsupported(&both), Unsupported::Repeated);
    let minf = with(|t| t.dinf = [dinf(1), bx(b"stbl", &[])].concat());
    assert_eq!(unsupported(&minf), Unsupported::Repeated);
    // what holds for the whole file
    for more in [mvhd(1000), mvex(&[]).repeat(2)] {
        let file = first(&[trak()], &more, &media());
        assert_eq!(fault_of(&file), Fault::Repeated);
    }
    let trex = mvex(&[[1, 1, 0, 0], [1, 1, 0, 0]]);
    assert_eq!(
        fault_of(&first(&[trak()], &trex, &media())),
        Fault::Repeated
    );
    // a second `moov`: before the end of the track and behind it
    let again = moov(&[trak()], &[], 0);
    let file = [with(|_| ()), again.clone()].concat();
    let told = read(&file, 1);
    assert!(told.clean && told.bytes == media());
    assert_eq!(told.summary.tail.as_ref().map(fault), Some(Fault::Repeated));
    let file = [fragmented(|b| vec![traf(b)], &media()), again].concat();
    assert_eq!(stops(&file, 1), (Fault::Repeated, media()));
    // and in a fragment
    for more in [tfhd(1, 0, &[]), tfdt(0).repeat(2)] {
        let file = fragmented(|b| vec![[traf(b), more.clone()].concat()], &media());
        assert_eq!(stops(&file, 1), (Fault::Repeated, vec![]));
    }
}

/// Which fields a box of another version has is not known.
#[test]
fn a_version_that_is_not_known_is_refused() {
    let of = |kind: &[u8; 4], version: u8| {
        let mut trak = trak();
        trak.edts = bx(b"edts", &full(b"elst", 0, 0, &words(&[0])));
        let mut file = first(&[trak], &[], &media());
        let at = file.windows(4).position(|of| of == kind).unwrap();
        file[at + 4] = version;
        file
    };
    for kind in [b"mvhd", b"tkhd", b"mdhd", b"elst"] {
        for version in [2, 255] {
            assert_eq!(fault_of(&of(kind, version)), Fault::Version, "{kind:?}");
        }
    }
}

/// What stands in an `stsd` behind the entries it says it has.
#[test]
fn what_follows_the_sample_entries_refuses_the_track() {
    let entry = bx(b"mlpa", &sound(0, 1, &[]));
    for behind in [sized(b"enca", 900, &[0; 20]), vec![1], entry.clone()] {
        let data = [words(&[1]), entry.clone(), behind].concat();
        let file = with(|t| t.stsd = full(b"stsd", 0, 0, &data));
        assert_eq!(unsupported(&file), Unsupported::SampleEntry);
    }
}

/// What kind of track it is may be said behind its tables.
#[test]
fn the_tables_of_a_track_that_is_no_audio_are_no_matter_in_any_order() {
    let long = [&words(&[0, 9])[..], &[0; 4]].concat();
    let bad: [fn(&mut Trak, &[u8]); 4] = [
        |t, long| t.sizes = full(b"stsz", 0, 0, long),
        |t, _| t.sizes = full(b"stz2", 0, 0, &words(&[5, 0])),
        |t, _| t.stsc = bx(b"stsc", &[0; 5]),
        |t, _| t.stts = table(b"stts", 2, &[1, 1]),
    ];
    for (i, change) in bad.iter().enumerate() {
        for behind in [false, true] {
            let of = |id, codec| {
                let mut trak = Trak::new(id, codec, &[8; 4], 1);
                change(&mut trak, &long);
                if behind {
                    trak.in_mdia = std::mem::take(&mut trak.hdlr);
                }
                trak
            };
            let ours = other_id(trak(), 2);
            let file = first(&[of(1, b"avc1"), ours.clone()], &[], &media());
            assert_eq!(read(&file, 2).bytes, media(), "{i} {behind}");
            // of audio they refuse the file as ever
            let why = fault_of(&first(&[of(1, b"mlpa"), ours], &[], &media()));
            let expected = [
                Fault::Count,
                Fault::SampleTables,
                Fault::Short,
                Fault::Count,
            ];
            assert_eq!(why, expected[i], "{i} {behind}");
        }
    }
    // and a track that is sound is read whichever way round
    let file = with(|t| t.in_mdia = std::mem::take(&mut t.hdlr));
    assert_eq!(read(&file, 1).bytes, media());
}

fn other_id(mut trak: Trak, id: u32) -> Trak {
    trak.tkhd = tkhd(id);
    trak
}

#[test]
fn a_track_without_its_tables_is_not_read() {
    let without: [fn(&mut Trak); 3] = [
        |t| t.stts = vec![],
        |t| t.stsc = vec![],
        |t| t.sizes = vec![],
    ];
    for change in without {
        assert_eq!(unsupported(&with(change)), Unsupported::NoTables);
    }
    let none = with(|t| t.stsd = vec![]);
    assert_eq!(unsupported(&none), Unsupported::SampleEntry);
    for (count, entry) in [
        (2, bx(b"mlpa", &sound(0, 1, &[]))),
        (0, bx(b"mlpa", &sound(0, 1, &[]))),
        (1, bx(b"mlpa", &[0; 27])),
        (1, bx(b"mlpa", &[0; 7])),
        (1, bx(b"mlpa", &sound(0, 1, &sized(b"dmlp", 90, &[])))),
        (1, sized(b"mlpa", 90, &sound(0, 1, &[]))),
    ] {
        let data = [words(&[count]), entry].concat();
        let file = with(|t| t.stsd = full(b"stsd", 0, 0, &data));
        assert_eq!(unsupported(&file), Unsupported::SampleEntry);
    }
}

// 5: chunks that overlap or go back, and samples of nothing

#[test]
fn a_chunk_that_goes_back_or_overlaps_ends_the_track() {
    let units = units();
    for (chunk, place) in [(1, 0), (1, 339), (3, 340), (2, 1)] {
        let file = with(|t| t.offsets[chunk] = place);
        let read = units[..2 * chunk].concat();
        assert_eq!(stops(&file, 1), (Fault::Backwards, read), "{chunk} {place}");
    }
    // the same media data ten thousand times over
    let samples = vec![1000; 10_000];
    let mut trak = Trak::new(1, b"ec-3", &samples, 1);
    trak.offsets.fill(0);
    let bytes = syncframe(1000, 1);
    let file = first(&[trak], &[], &bytes);
    assert_eq!(stops(&file, 1), (Fault::Backwards, bytes.clone()));
    let one = |base: i64| vec![[tfhd(1, FROM_MOOF, &[]), trun(&[1000], Some(0), base)].concat()];
    let init = first(
        &[Trak::new(1, b"ec-3", &[], 1)],
        &mvex(&[[1, 1, 0, 0]]),
        &[],
    );
    let back = |base: i64| one(base - 8 - bytes.len() as i64 - 8);
    let file = [init, fragment(one, &bytes), fragment(back, &bytes)].concat();
    let (why, got) = stops(&file, 1);
    assert!(matches!(why, Fault::Backwards | Fault::OutsideMedia));
    assert_eq!(got, bytes);
}

#[test]
fn samples_of_nothing_are_damage() {
    let mut of = sizes(&units());
    of[2] = 0;
    let file = with(|t| t.sizes = stsz(&of));
    assert_eq!(stops(&file, 1), (Fault::EmptySample, units()[..2].concat()));
    let file = fragmented(
        |b| vec![[tfhd(1, FROM_MOOF, &[]), trun(&of, Some(0), b)].concat()],
        &media(),
    );
    assert_eq!(stops(&file, 1), (Fault::EmptySample, vec![]));
    // a thousand million of them in twenty bytes, and as many of eight
    let many = |size: u32| {
        move |base: i64| {
            let run = full(b"trun", 0, 1, &words(&[1_000_000_000, base as u32]));
            vec![[tfhd(1, FROM_MOOF | 0x10, &words(&[size])), run].concat()]
        }
    };
    let file = fragmented(many(0), &media());
    assert_eq!(stops(&file, 1), (Fault::EmptySample, vec![]));
    let sound = unit(8, true, 0).repeat(4);
    let file = [fragmented(many(8), &sound), bx(b"free", &[0; 80])].concat();
    assert_eq!(stops(&file, 1), (Fault::OutsideMedia, sound));
    // and one that is larger than any
    let large = with(|t| t.sizes = full(b"stsz", 0, 0, &words(&[limits::SAMPLE + 1, 7])));
    assert_eq!(stops(&large, 1), (Fault::SampleTooLarge, vec![]));
}

#[test]
fn a_sample_is_inside_the_media_data() {
    let long = first(&[trak()], &[], &[]).len() as u64;
    // in `ftyp`, in `moov`, at the head of the media data
    for place in [8, 60, long - 1] {
        let file = with(|t| t.offsets[0] = place.wrapping_sub(long));
        assert_eq!(stops(&file, 1), (Fault::OutsideMedia, vec![]));
    }
    // in a box behind them, and across their end
    let behind = with(|t| t.offsets[3] = 1450 + 8);
    let file = [behind, bx(b"free", &[0; 80])].concat();
    assert_eq!(
        stops(&file, 1),
        (Fault::OutsideMedia, units()[..6].concat())
    );
    for over in [1, 2] {
        let file = [with(|t| t.offsets[3] += over), bx(b"free", &[0; 80])].concat();
        assert_eq!(
            stops(&file, 1),
            (Fault::OutsideMedia, units()[..6].concat())
        );
    }
}

// 6: fragments

#[test]
fn a_fragment_that_breaks_the_format_gives_nothing() {
    let of = sizes(&units());
    let run = |base| trun(&of, Some(0), base);
    type Traf<'a> = Box<dyn Fn(i64) -> Vec<u8> + 'a>;
    let bad: [(Traf<'_>, Fault); 13] = [
        (Box::new(run), Fault::Short),
        (
            Box::new(|b| [tfhd(1, 0x1_0000, &[]), run(b)].concat()),
            Fault::NotEmpty,
        ),
        (
            Box::new(|b| [tfhd(1, 2, &words(&[2])), run(b)].concat()),
            Fault::SampleEntry,
        ),
        (
            Box::new(|b| [tfhd(1, 2, &words(&[0])), run(b)].concat()),
            Fault::SampleEntry,
        ),
        (
            Box::new(|b| [tfhd(1, 0x10, &[]), run(b)].concat()),
            Fault::Short,
        ),
        (
            // flags of the samples, which are not used and are not there
            Box::new(|b| [tfhd(1, 0x20, &[]), run(b)].concat()),
            Fault::Short,
        ),
        (
            // flags of the first sample, and of each
            Box::new(|b| {
                let data = words(&[1, b as u32, 0, 40, 0]);
                let run = full(b"trun", 0, SIZE | 0x405, &data);
                [tfhd(1, FROM_MOOF, &[]), run].concat()
            }),
            Fault::Flags,
        ),
        (
            Box::new(|b| [traf(b), full(b"tfdt", 2, 0, &[0; 8])].concat()),
            Fault::Version,
        ),
        (
            Box::new(|b| [traf(b), full(b"senc", 0, 0, &[0; 4])].concat()),
            Fault::Encrypted,
        ),
        (
            Box::new(|b| {
                let mut id = *b"\xa2\x39\x4f\x52\x5a\x9b\x4f\x14\xa2\x44\x6c\x42\x7c\x64\x8d\xf4";
                let hidden = bx(b"uuid", &id);
                id[0] = 0;
                [bx(b"uuid", &id), traf(b), hidden].concat()
            }),
            Fault::Encrypted,
        ),
        (
            Box::new(|b| [traf(b), full(b"trun", 0, SIZE, &words(&[2, 8]))].concat()),
            Fault::Count,
        ),
        (
            Box::new(|b| [traf(b), full(b"trun", 0, 0, &words(&[1, 8]))].concat()),
            Fault::Count,
        ),
        (
            Box::new(|b| [traf(b), sized(b"free", 9, &[])].concat()),
            Fault::PastParent,
        ),
    ];
    for (i, (traf_of, why)) in bad.iter().enumerate() {
        let file = fragmented(|base| vec![traf_of(base)], &media());
        assert_eq!(stops(&file, 1), (*why, vec![]), "{i}");
        // behind a fragment that is sound
        let sound = fragmented(|base| vec![traf(base)], &media());
        let file = [sound, fragment(|base| vec![traf_of(base)], &media())].concat();
        assert_eq!(stops(&file, 1), (*why, media()), "{i}");
    }
    // the box that hides it is no matter without the type
    let mut plain = vec![0; 16];
    plain[1] = 0x39;
    let file = fragmented(|b| vec![[traf(b), bx(b"uuid", &plain)].concat()], &media());
    assert_eq!(read(&file, 1).bytes, media());
}

#[test]
fn a_track_that_is_not_said_to_have_fragments_has_none() {
    let init = first(
        &[Trak::new(1, b"mlpa", &[], 1)],
        &mvex(&[[2, 1, 40, 0]]),
        &[],
    );
    let file = [init, fragment(|b| vec![traf(b)], &media())].concat();
    assert_eq!(stops(&file, 1), (Fault::NoDefaults, vec![]));
    // nor has one of a file without `mvex`, whose sound is not whole then
    let file = [with(|_| ()), fragment(|b| vec![traf(b)], &media())].concat();
    assert_eq!(stops(&file, 1), (Fault::NoDefaults, media()));
}

/// What a fragment without a base of its own counts from is behind the
/// samples of the one before, and how large those are nothing says.
#[test]
fn a_base_that_cannot_be_known_is_damage() {
    let of = sizes(&units());
    let trafs = |base: i64| {
        vec![
            [
                tfhd(9, 0, &[]),
                full(b"trun", 0, 1, &words(&[1, base as u32])),
            ]
            .concat(),
            [tfhd(1, 0, &[]), trun(&of, None, 0)].concat(),
        ]
    };
    let file = fragmented(trafs, &[vec![0; 4], media()].concat());
    assert_eq!(stops(&file, 1), (Fault::OutsideMedia, vec![]));
}

#[test]
fn a_fragment_does_not_overtake_the_media_data_before_it() {
    let init = first(
        &[Trak::new(1, b"mlpa", &[], 1)],
        &mvex(&[[1, 1, 40, 0]]),
        &[],
    );
    let long = fragment(|b| vec![traf(b)], &[]).len() as i64 - 8;
    // two `moof`, and then the media data of both
    let one = fragment(|b| vec![traf(b + long)], &[]);
    let two = fragment(|b| vec![traf(b + media().len() as i64 + 8)], &[]);
    let head = |file: &[u8]| file[..file.len() - 8].to_vec();
    let mdat = bx(b"mdat", &media());
    let file = [init, head(&one), head(&two), mdat.clone(), mdat].concat();
    assert_eq!(stops(&file, 1), (Fault::Order, vec![]));
    // a fragment before there are tracks
    let file = [ftyp(), one].concat();
    assert_eq!(fault_of(&file), Fault::NoMovie);
}

#[test]
fn a_fragment_header_is_only_so_large() {
    let more = |size: u64| {
        let pad = size as usize - 8 - traf(0).len() - 16 - 8;
        let file = fragmented(
            |b| vec![[traf(b), bx(b"free", &vec![0; pad])].concat()],
            &media(),
        );
        open(&file, 1).unwrap()
    };
    assert_eq!(more(limits::FRAGMENT).bytes, media());
    let told = more(limits::FRAGMENT + 1);
    assert_eq!(told.errors.last().map(fault), Some(Fault::FragmentTooLarge));
}

// 7: encryption, other files, compression

#[test]
fn what_is_encrypted_or_elsewhere_is_refused_by_name() {
    let clean = bx(b"mlpa", &sound(0, 1, &[]));
    let hidden = bx(b"mlpa", &sound(0, 1, &bx(b"sinf", &bx(b"frma", b"mlpa"))));
    let open_ = bx(b"enca", &sound(0, 1, &bx(b"sinf", &bx(b"frma", b"mlpa"))));
    for entries in [
        vec![open_.clone()],
        vec![hidden.clone()],
        // the type says it, whatever is in it
        vec![bx(b"enca", &sound(0, 1, &[]))],
        // the track begins in the clear and goes over to the other
        vec![clean.clone(), open_.clone()],
        vec![clean.clone(), hidden],
    ] {
        let file = with(|t| t.stsd = stsd(&entries));
        assert_eq!(unsupported(&file), Unsupported::Encrypted);
    }
    let mixed = [clean.clone(), bx(b"ec-3", &sound(0, 1, &[]))];
    let file = with(|t| t.stsd = stsd(&mixed));
    assert_eq!(unsupported(&file), Unsupported::Mixed);
    // two of one codec are read
    let file = with(|t| {
        t.stsd = stsd(&[clean.clone(), clean.clone()]);
        t.stsc = table(b"stsc", 2, &[1, 2, 1, 4, 1, 2]);
    });
    assert_eq!(read(&file, 1).bytes, media());
    // an encrypted track beside it is no matter
    let mut video = Trak::new(2, b"encv", &[], 1);
    video.hdlr = hdlr(b"vide", b"");
    let file = first(&[video, trak()], &[], &media());
    assert_eq!(read(&file, 1).bytes, media());

    let other = [
        full(b"url ", 0, 1, &[]),
        full(b"url ", 0, 0, b"https://example.org/a.mp4\0"),
    ];
    let dref = |entries: &[u8], count: u32| {
        bx(
            b"dinf",
            &full(b"dref", 0, 0, &[&words(&[count]), entries].concat()),
        )
    };
    let external: [fn(&mut Trak); 3] = [
        |t| t.dinf = dinf(0),
        |t| t.dinf = vec![],
        |t| t.stsd = stsd(&[bx(b"mlpa", &sound(0, 0, &[]))]),
    ];
    for change in external {
        assert_eq!(unsupported(&with(change)), Unsupported::External);
    }
    for (reference, why) in [
        (1, None),
        (2, Some(Unsupported::External)),
        (3, Some(Unsupported::External)),
    ] {
        let file = with(|t| {
            t.dinf = dref(&other.concat(), 2);
            t.stsd = stsd(&[bx(b"mlpa", &sound(0, reference, &[]))]);
        });
        let demux = Demux::probe(&file[..]).unwrap();
        assert_eq!(demux.tracks()[0].unsupported, why);
    }
    let file = with(|t| t.dinf = dref(&other.concat(), 3));
    assert_eq!(fault_of(&file), Fault::Count);
}

#[test]
fn a_list_of_tracks_that_is_compressed_or_elsewhere_is_refused() {
    for (kind, why) in [
        (b"cmov", Fault::CompressedMovie),
        (b"rmra", Fault::ReferenceMovie),
    ] {
        let file = [ftyp(), bx(b"moov", &bx(kind, &[0; 50]))].concat();
        assert_eq!(fault_of(&file), why);
    }
    for kind in [b"!mov", b"!mof"] {
        let file = [ftyp(), bx(kind, &[0; 50])].concat();
        assert_eq!(fault_of(&file), Fault::CompressedMovie);
    }
    let file = [
        fragmented(|b| vec![traf(b)], &media()),
        bx(b"!mof", &[0; 50]),
    ]
    .concat();
    assert_eq!(stops(&file, 1), (Fault::CompressedMovie, media()));
}

// 8: the number of tracks and what they are called

#[test]
fn tracks_have_ids_of_their_own_and_there_are_not_too_many() {
    assert_eq!(fault_of(&with(|t| t.tkhd = tkhd(0))), Fault::TrackId);
    assert_eq!(fault_of(&with(|t| t.tkhd = vec![])), Fault::TrackId);
    assert_eq!(
        fault_of(&first(&[trak(), trak()], &[], &[])),
        Fault::TrackIdTwice
    );
    let many = |count: u32| {
        let traks: Vec<u8> = (1..=count).flat_map(|id| bx(b"trak", &tkhd(id))).collect();
        [ftyp(), bx(b"moov", &traks)].concat()
    };
    let file = many(limits::TRACKS as u32);
    assert_eq!(
        Demux::probe(&file[..]).unwrap().tracks().len(),
        limits::TRACKS
    );
    assert_eq!(
        fault_of(&many(limits::TRACKS as u32 + 1)),
        Fault::TooManyTracks
    );
    let trex: Vec<[u32; 4]> = (0..=limits::TRACKS as u32)
        .map(|id| [id, 1, 0, 0])
        .collect();
    let file = first(&[trak()], &mvex(&trex), &[]);
    assert_eq!(fault_of(&file), Fault::TooManyTracks);
}

#[test]
fn a_name_is_only_so_long() {
    let file = with(|t| t.hdlr = hdlr(b"soun", &b"\x1b[31m".repeat(200_000)));
    let demux = Demux::probe(&file[..]).unwrap();
    let name = demux.tracks()[0].name.clone().unwrap();
    assert_eq!(name.len(), limits::NAME);
    assert_eq!(read(&file, 1).bytes, media());
}

#[test]
fn there_are_only_so_many_entries() {
    let entry = bx(b"mlpa", &sound(0, 1, &[]));
    let url = full(b"url ", 0, 1, &[]);
    let of = |entries: usize, references: usize| {
        with(|t| {
            t.stsd = stsd(&vec![entry.clone(); entries]);
            let count = words(&[references as u32]);
            let dref = full(b"dref", 0, 0, &[count, url.repeat(references)].concat());
            t.dinf = bx(b"dinf", &dref);
        })
    };
    let most = limits::ENTRIES;
    assert_eq!(read(&of(most, most), 1).bytes, media());
    for file in [of(most + 1, 1), of(1, most + 1)] {
        assert_eq!(unsupported(&file), Unsupported::TooManyEntries);
    }
}

/// What a byte that is no text becomes is longer than it.
#[test]
fn a_name_and_a_language_are_only_so_long_whatever_is_in_them() {
    let file = with(|t| {
        t.hdlr = hdlr(b"soun", &[0xff; 5000]);
        t.in_mdia = full(b"elng", 0, 0, &[0xff; 5000]);
    });
    let demux = Demux::probe(&file[..]).unwrap();
    let track = &demux.tracks()[0];
    let name = track.name.as_deref().unwrap();
    // three bytes each
    assert_eq!(name, "\u{fffd}".repeat(limits::NAME / 3));
    assert_eq!(track.language, "\u{fffd}".repeat(limits::LANGUAGE / 3));
}

// 9: time

#[test]
fn a_timescale_of_nothing_is_refused() {
    assert_eq!(
        unsupported(&with(|t| t.mdhd = mdhd(0))),
        Unsupported::Timescale
    );
    assert_eq!(
        unsupported(&with(|t| t.mdhd = vec![])),
        Unsupported::Timescale
    );
    let file = [ftyp(), bx(b"moov", &mvhd(0))].concat();
    assert_eq!(fault_of(&file), Fault::Timescale);
}

#[test]
fn times_change_nothing_about_the_sound() {
    // too few of them, and none
    for (times, missing) in [(&[3, 40][..], 4), (&[], 7), (&[0, 1, 0, 2], 7)] {
        let file = with(|t| t.stts = table(b"stts", times.len() / 2, times));
        let told = read(&file, 1);
        assert_eq!((told.faults(), told.bytes), (vec![], media()));
        assert_eq!(told.timing.anomaly_count, missing);
        assert_eq!(told.timing.anomalies[0].kind, AnomalyKind::Missing);
    }
    // to the end of all time and back
    let one = |time: u64| {
        move |base: i64| {
            let run = trun(&sizes(&units()), Some(0), base);
            vec![[tfhd(1, FROM_MOOF, &[]), tfdt(time), run].concat()]
        }
    };
    let file = [
        fragmented(one(u64::MAX - 50), &media()),
        fragment(one(5), &media()),
    ]
    .concat();
    let told = read(&file, 1);
    assert_eq!((told.faults(), told.bytes), (vec![], media().repeat(2)));
    let kinds: Vec<_> = told
        .timing
        .anomalies
        .iter()
        .map(|a| (a.sample, a.kind))
        .collect();
    let mut expected: Vec<_> = (2..7).map(|i| (i, AnomalyKind::Missing)).collect();
    expected.push((7, AnomalyKind::Backwards));
    assert_eq!(kinds, expected);
    let last = told.timing.anomalies[5];
    assert_eq!((last.time, last.previous), (Some(5), Some(u64::MAX - 10)));
    assert_eq!(last.track_offset, media().len() as u64);
    assert!(file[last.offset as usize..].starts_with(&media()));
    // only so many are kept
    let samples = vec![unit(8, true, 0); 1000];
    let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 1000);
    trak.stts = table(b"stts", 0, &[]);
    let told = read(&first(&[trak], &[], &samples.concat()), 1);
    assert_eq!(told.timing.anomaly_count, 1000);
    assert_eq!(told.timing.anomalies.len(), limits::ANOMALIES);
}

/// Samples without a time leave none to go on from.
#[test]
fn a_time_that_was_lost_is_not_made_up() {
    let of = sizes(&units());
    for (times, missing) in [(&[][..], 7), (&[3, 40], 4), (&[4, 40], 0)] {
        let mut trak = Trak::new(1, b"mlpa", &of[..4], 2);
        trak.stts = table(b"stts", times.len() / 2, times);
        let init = first(&[trak], &mvex(&[[1, 1, 40, 0]]), &units()[..4].concat());
        let run = |base| vec![[tfhd(1, FROM_MOOF, &[]), trun(&of[4..], Some(0), base)].concat()];
        let told = read(&[init, fragment(run, &units()[4..].concat())].concat(), 1);
        assert_eq!((told.faults(), told.bytes), (vec![], media()));
        assert_eq!(told.timing.anomaly_count, missing);
        let known = (missing == 0).then_some(160);
        assert_eq!(told.marks.last().unwrap().time, known);
    }
}

// 10: inputs that are cut

#[test]
fn a_file_that_is_cut_anywhere_says_so() {
    let samples = units();
    let ends: Vec<usize> = samples
        .iter()
        .scan(0, |at, sample| {
            *at += sample.len();
            Some(*at)
        })
        .collect();
    let front = with(|_| ());
    let sound = front.len() - media().len();
    for len in 8..front.len() {
        let file = &front[..len];
        if len < sound {
            // in the list of tracks or before the media data
            let at = match open_any(file) {
                Err(Error::Cut { offset }) => offset,
                Err(Error::Damaged {
                    fault: Fault::NoMovie,
                    offset,
                    ..
                }) => offset,
                Ok(told) => told.cut_at(),
                Err(e) => panic!("{len}: {e}"),
            };
            assert_eq!(at, len as u64);
            continue;
        }
        let told = read(file, 1);
        assert_eq!(told.cut_at(), len as u64);
        assert_eq!(told.bytes, media()[..len - sound]);
        let whole = ends.iter().filter(|&&end| end <= len - sound).count();
        assert_eq!(told.summary.samples, whole as u64);
    }
    // a list of tracks at the end that is not there
    let back = last(&[trak()], &[], &media());
    for len in [40, 1000, back.len() - 700, back.len() - 1] {
        assert!(matches!(
            Demux::probe_seekable(Cursor::new(&back[..len])),
            Err(Error::Cut { offset }) if offset == len as u64
        ));
    }
    let whole = &back[..ftyp().len() + 8 + media().len()];
    let error = Demux::probe_seekable(Cursor::new(whole)).unwrap_err();
    assert_eq!(fault(&error), Fault::NoMovie);
}

fn open_any(file: &[u8]) -> Result<Told, Error> {
    let demux = Demux::probe(file)?;
    assert!(!demux.tracks().is_empty());
    open(file, 1)
}

#[test]
fn a_file_that_is_cut_in_a_fragment_says_so() {
    let init = fragmented(|b| vec![traf(b)], &media());
    let more = fragment(|b| vec![traf(b)], &media());
    let file = [&init[..], &more].concat();
    let sound = file.len() - media().len();
    for len in init.len() + 1..file.len() {
        let told = read(&file[..len], 1);
        assert_eq!(told.cut_at(), len as u64);
        let more = len.saturating_sub(sound);
        assert_eq!(told.bytes.len(), media().len() + more);
    }
    // between two fragments nothing says that there was another
    assert!(read(&init, 1).clean);
}

/// The place an input is cut at is where the reader stands, whether it read
/// or seeked to it.
#[test]
fn a_cut_behind_the_sound_is_at_the_end_of_the_file() {
    let sound = with(|_| ());
    for len in [100, limits::BUFFER, 3 * limits::BUFFER] {
        let file = [&sound[..], &sized(b"free", 1 << 20, &vec![0; len])].concat();
        let told = read(&file, 1);
        assert!(told.clean && told.bytes == media());
        let end = file.len() as u64;
        assert!(matches!(told.summary.tail, Some(Error::Cut { offset }) if offset == end));
        assert_eq!(told.place, end);
    }
}

#[test]
fn a_list_of_tracks_at_the_end_is_for_a_file_with_a_name() {
    let file = last(&[trak()], &[], &media());
    let error = Demux::probe(&file[..]).unwrap_err();
    assert!(matches!(error, Error::MovieAfterMedia));
    assert!(error.to_string().contains("give the file by its name"));
    assert_eq!(read(&file, 1).bytes, media());
}

#[test]
fn an_input_that_fails_says_what_it_said() {
    #[derive(Debug)]
    struct Failing(Cursor<Vec<u8>>, u64);
    impl Read for Failing {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let left = self.1 - self.0.position();
            if left == 0 {
                return Err(io::Error::other("the disk is gone"));
            }
            let most = out.len().min(left as usize);
            self.0.read(&mut out[..most])
        }
    }
    let file = with(|_| ());
    let sound = file.len() - media().len();
    let error = Demux::probe(Failing(Cursor::new(file.clone()), 50)).unwrap_err();
    assert!(matches!(error, Error::Io { offset: 50, .. }));
    let demux = Demux::probe(Failing(Cursor::new(file), sound as u64 + 60)).unwrap();
    let key = demux.tracks()[0].key();
    let told = harness::drain(&mut demux.select(key).unwrap(), 1 << 16);
    assert_eq!(told.bytes, media()[..60]);
    let error = told.errors.last().unwrap();
    assert!(matches!(error, Error::Io { .. }));
    assert!(error.to_string().ends_with("the disk is gone"));
}

/// The tables of a file are read while its track is, and it may have become
/// shorter since it was opened.
#[test]
fn a_file_that_shrinks_says_so() {
    #[derive(Debug)]
    struct Shrinking<'a>(Cursor<Vec<u8>>, &'a Cell<u64>);
    impl Read for Shrinking<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let left = self.1.get().saturating_sub(self.0.position());
            let most = left.min(out.len() as u64) as usize;
            self.0.read(&mut out[..most])
        }
    }
    impl Seek for Shrinking<'_> {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    let file = with(|_| ());
    let table = file.windows(4).position(|kind| kind == b"stco").unwrap() as u64;
    let len = Cell::new(u64::MAX);
    let demux = Demux::probe_seekable(Shrinking(Cursor::new(file), &len)).unwrap();
    let key = demux.tracks()[0].key();
    let mut reader = demux.select(key).unwrap();
    // the type, the version, the count, and the first of the offsets
    len.set(table + 4 + 8 + 4);
    let told = harness::drain(&mut reader, 1 << 16);
    assert!(told.bytes.is_empty() && !told.clean);
    assert_eq!(told.cut_at(), len.get());
}

// 11: memory

/// An input that counts what is asked of it and is as long as it says.
#[derive(Debug)]
struct Endless {
    head: Vec<u8>,
    at: u64,
    len: u64,
}

impl Read for Endless {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = (self.len - self.at).min(out.len() as u64) as usize;
        for (i, byte) in out[..n].iter_mut().enumerate() {
            *byte = *self.head.get(self.at as usize + i).unwrap_or(&0);
        }
        self.at += n as u64;
        Ok(n)
    }
}

#[test]
fn metadata_is_only_so_large() {
    // a name of the encryption of a sample entry, say, of 9 MiB
    let of = |size: usize| {
        let boxes = bx(b"free", &vec![0; size]);
        with(|t| t.stsd = stsd(&[bx(b"mlpa", &sound(0, 1, &boxes))]))
    };
    assert_eq!(read(&of(7 << 20), 1).bytes, media());
    assert_eq!(fault_of(&of(8 << 20)), Fault::MetadataTooLarge);
    // of two tracks together
    let boxes = bx(b"free", &vec![0; 5 << 20]);
    let stsd = stsd(&[bx(b"mlpa", &sound(0, 1, &boxes))]);
    let mut one = trak();
    one.stsd = stsd;
    let mut two = one.clone();
    two.tkhd = tkhd(2);
    assert_eq!(
        fault_of(&first(&[one, two], &[], &[])),
        Fault::MetadataTooLarge
    );
    // what is not used may be of any size, and is not kept, also behind the
    // fields that are
    let file = with(|t| {
        let more = [words(&[0, 0, 48_000, 0, 0]), vec![0; 9 << 20]].concat();
        t.mdhd = full(b"mdhd", 0, 0, &more);
    });
    assert_eq!(read(&file, 1).bytes, media());
    let file = with(|t| t.in_trak = bx(b"udta", &vec![0; 9 << 20]));
    assert_eq!(read(&file, 1).bytes, media());
}

#[test]
fn a_box_that_says_it_is_large_costs_what_arrives() {
    for kind in [b"moov", b"mdat", b"free"] {
        let file = [ftyp(), large(kind, 1 << 40, &[0; 1000])].concat();
        let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
        assert!(matches!(
            error,
            Error::Cut { .. }
                | Error::Damaged {
                    fault: Fault::Size,
                    ..
                }
        ));
    }
    // a hundred megabytes of nothing before the tracks
    let mut head = [ftyp(), large(b"free", 100 << 20, &[])].concat();
    let len = ftyp().len() as u64 + (100 << 20);
    head.truncate(ftyp().len() + 16);
    let error = Demux::probe(Endless { head, at: 0, len }).unwrap_err();
    assert_eq!(fault(&error), Fault::NoMovie);
}

// the size of a sample

/// Two sizes that are wrong by as much leave the bytes of the track as they
/// were, and are told all the same.
#[test]
fn a_size_that_is_not_that_of_the_frame_is_told() {
    let units = units();
    let right = sizes(&units);
    for i in 0..5 {
        for (one, two) in [(2, -2), (-2, 2)] {
            let mut of = right.clone();
            of[i] = of[i].saturating_add_signed(one);
            of[i + 1] = of[i + 1].saturating_add_signed(two);
            // one chunk, so that the bytes stay together
            let mut trak = Trak::new(1, b"mlpa", &right, 7);
            trak.sizes = stsz(&of);
            let told = read(&first(&[trak], &[], &media()), 1);
            assert_eq!(told.faults(), [Fault::SampleSize; 2], "{i}");
            assert_eq!(told.bytes, media());
            assert_eq!(told.summary.damages, 2);
        }
    }
    let of = |codec: &[u8; 4], samples: &[Vec<u8>], sizes_: &[u32]| {
        let mut trak = Trak::new(1, codec, &sizes(samples), 9);
        trak.sizes = stsz(sizes_);
        read(&first(&[trak], &[], &samples.concat()), 1)
    };
    let frames = vec![ac3_frame(3); 3];
    for sizes in [[130, 126, 128], [126, 130, 128], [128, 130, 126]] {
        let told = of(b"ac-3", &frames, &sizes);
        assert_eq!(told.faults(), [Fault::SampleSize; 2]);
        assert_eq!(told.bytes, frames.concat());
    }
    // the second of two syncframes in a sample is what does not fit
    let frames = vec![[syncframe(64, 1), syncframe(80, 2)].concat(); 3];
    for sizes in [[146, 142, 144], [142, 146, 144], [144, 146, 142]] {
        let told = of(b"ec-3", &frames, &sizes);
        assert_eq!(told.faults(), [Fault::SampleSize; 2]);
        assert_eq!(told.bytes, frames.concat());
    }
    // two AC-3 syncframes are two samples
    let told = of(b"ac-3", &[ac3_frame(1).repeat(2)], &[256]);
    assert_eq!(told.faults(), [Fault::SampleSize]);
}

#[test]
fn a_truehd_track_begins_with_a_major_sync() {
    let samples = [unit(40, false, 1), unit(40, true, 2)];
    let trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let file = first(&[trak], &[], &samples.concat());
    let told = read(&file, 1);
    assert_eq!(told.faults(), [Fault::NoMajorSync]);
    assert_eq!(told.bytes, samples.concat());
    let at = file.len() as u64 - 80;
    assert!(matches!(told.errors[0], Error::Damaged { offset, .. } if offset == at));
}

#[test]
fn what_is_no_mp4_file_is_not_taken_for_one() {
    for bytes in [
        &b""[..],
        b"\0\0\0",
        b"RIFF\0\0\0\0WAVE",
        &ac3_frame(0),
        &units()[0],
    ] {
        assert!(matches!(refused(bytes), Error::NotMp4));
    }
}

/// A fragment whose type was damaged is passed over as the format wants it,
/// and is counted.
#[test]
fn boxes_of_no_known_type_are_counted() {
    let mut more = fragment(|b| vec![traf(b)], &media());
    more[7] ^= 1;
    let file = [fragmented(|b| vec![traf(b)], &media()), more].concat();
    let told = read(&file, 1);
    assert_eq!((told.faults(), told.bytes), (vec![], media()));
    assert_eq!(told.summary.unknown_boxes, 1);
}
