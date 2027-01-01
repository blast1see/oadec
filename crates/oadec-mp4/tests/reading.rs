//! Files that are sound: the bytes of each track are those that were put in.

mod common;
mod harness;

use std::io::{Cursor, Read};

use common::*;
use harness::{open, read};
use oadec_mp4::{Codec, Demux, Error, Fault, Mark, TrackKind, Unsupported, limits};

const MLP: &[u8] = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.mlp");
const EC3: &[u8] = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.ec3");

/// The frames of a stream, by the length each states in its first bytes.
fn frames(stream: &[u8], mlp: bool) -> Vec<Vec<u8>> {
    let mut rest = stream;
    let mut frames = Vec::new();
    while rest.len() >= 4 {
        let len = if mlp {
            usize::from(u16::from_be_bytes([rest[0], rest[1]]) & 0xfff) * 2
        } else {
            (usize::from(u16::from_be_bytes([rest[2], rest[3]]) & 0x7ff) + 1) * 2
        };
        let (frame, after) = rest.split_at(len);
        frames.push(frame.to_vec());
        rest = after;
    }
    assert!(rest.is_empty());
    frames
}

fn stz2(bits: u32, sizes: &[u32]) -> Vec<u8> {
    let entries: Vec<u8> = match bits {
        4 => sizes
            .chunks(2)
            .map(|two| (two[0] << 4 | two.get(1).unwrap_or(&0)) as u8)
            .collect(),
        8 => sizes.iter().map(|&size| size as u8).collect(),
        _ => sizes
            .iter()
            .flat_map(|&size| (size as u16).to_be_bytes())
            .collect(),
    };
    let head = words(&[bits, sizes.len() as u32]);
    full(b"stz2", 0, 0, &[head, entries].concat())
}

#[test]
fn a_track_is_the_bytes_that_were_put_in() {
    for (codec, stream, mlp) in [(b"mlpa", MLP, true), (b"ec-3", EC3, false)] {
        let samples = frames(stream, mlp);
        for each in [1, 3, samples.len()] {
            let mut trak = Trak::new(7, codec, &sizes(&samples), each);
            for long in [false, true] {
                trak.long = long;
                for file in [
                    first(std::slice::from_ref(&trak), &[], stream),
                    last(std::slice::from_ref(&trak), &[], stream),
                ] {
                    let told = read(&file, 7);
                    assert!(told.clean && told.errors.is_empty());
                    assert!(told.bytes == stream, "{codec:?} {each}");
                    assert_eq!(told.summary.samples, samples.len() as u64);
                    assert!(told.summary.tail.is_none());
                    assert_eq!(told.timing.anomaly_count, 0);
                }
            }
        }
    }
}

#[test]
fn every_way_to_write_the_sizes_is_read() {
    let samples: Vec<Vec<u8>> = [8, 14, 10].map(|len| unit(len, true, 1)).to_vec();
    let media = samples.concat();
    for bits in [4, 8, 16] {
        let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
        trak.sizes = stz2(bits, &sizes(&samples));
        let told = read(&first(&[trak], &[], &media), 1);
        assert_eq!(told.faults(), []);
        assert_eq!(told.bytes, media);
        assert_eq!(told.summary.samples, 3);
    }
    let samples: Vec<Vec<u8>> = (0..5).map(ac3_frame).collect();
    let mut trak = Trak::new(1, b"ac-3", &sizes(&samples), 2);
    trak.sizes = full(b"stsz", 0, 0, &words(&[128, 5]));
    let told = read(&first(&[trak], &[], &samples.concat()), 1);
    assert_eq!(told.faults(), []);
    assert_eq!(told.bytes, samples.concat());
}

/// Tables that are longer than the part of them that is read at a time.
#[test]
fn tables_of_many_pages_are_read_to_their_end() {
    let count = 40_000usize;
    let samples: Vec<Vec<u8>> = (0..count)
        .map(|i| unit(8 + 2 * (i % 5), true, i as u8))
        .collect();
    let media = samples.concat();
    // chunks of one and of two samples in turn: a run for each
    let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 1);
    let (mut offsets, mut runs, mut times) = (vec![], vec![], vec![]);
    let (mut at, mut next, mut each) = (0u64, 0, 1);
    while next < count {
        let n = each.min(count - next);
        offsets.push(at);
        runs.extend([offsets.len() as u32, n as u32, 1]);
        times.extend([n as u32, 40 + n as u32]);
        at += samples[next..next + n]
            .iter()
            .map(|s| s.len() as u64)
            .sum::<u64>();
        next += n;
        each = 3 - each;
    }
    trak.offsets = offsets;
    trak.long = true;
    trak.stsc = table(b"stsc", runs.len() / 3, &runs);
    trak.stts = table(b"stts", times.len() / 2, &times);
    assert!(runs.len() * 4 > 2 * limits::SMALL_PAGE && count * 4 > 2 * limits::PAGE);
    let end = times.chunks(2).map(|t| u64::from(t[0] * t[1])).sum::<u64>();
    for file in [
        first(std::slice::from_ref(&trak), &[], &media),
        last(&[trak], &[], &media),
    ] {
        let told = read(&file, 1);
        assert_eq!(told.faults(), []);
        assert!(told.bytes == media);
        assert_eq!(told.timing.end, Some(end));
    }
}

/// Two tracks whose chunks take turns, in two boxes of media data with
/// something else between them.
#[test]
fn a_track_is_read_from_between_the_others() {
    let sound = units();
    let video: Vec<Vec<u8>> = (0..7).map(|i| vec![0xee; 70_000 + i]).collect();
    let mut one = Trak::new(1, b"avc1", &sizes(&video), 1);
    let mut two = Trak::new(2, b"mlpa", &sizes(&sound), 1);
    let mut media = Vec::new();
    for i in 0..7 {
        if i == 4 {
            // the end of one `mdat` and the head of the next
            media.extend(bx(b"free", &[7; 90_000]));
            media.extend(large(b"mdat", u64::MAX, &[]));
        }
        one.offsets[i] = media.len() as u64;
        media.extend(&video[i]);
        two.offsets[i] = media.len() as u64;
        media.extend(&sound[i]);
    }
    let mut file = first(&[one, two], &[], &media);
    let begin = file.len() - media.len();
    let free = file
        .windows(4)
        .position(|w| w == b"free")
        .expect("it was put in")
        - 4;
    let second = free + 8 + 90_000;
    file[begin - 8..begin - 4].copy_from_slice(&((free - begin + 8) as u32).to_be_bytes());
    let size = (file.len() - second) as u64;
    file[second + 8..second + 16].copy_from_slice(&size.to_be_bytes());
    let told = read(&file, 2);
    assert_eq!(told.faults(), []);
    assert!(told.bytes == sound.concat());
    assert_eq!(told.marks.len(), 7);
    for (mark, unit) in told.marks.iter().zip(&sound) {
        assert!(file[mark.input_offset as usize..].starts_with(unit));
    }
    assert_eq!(
        open(&file, 1).unwrap_err().to_string(),
        "track 1 cannot be read: it is not an audio track"
    );
}

#[test]
fn media_data_may_go_on_to_the_end_of_the_file() {
    let samples = units();
    let media = samples.concat();
    let trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let mut file = first(&[trak], &[], &media);
    let at = file.len() - media.len() - 8;
    file[at..at + 4].fill(0);
    let told = read(&file, 1);
    assert!(told.clean && told.bytes == media);
}

#[test]
fn samples_of_more_than_one_syncframe_are_whole() {
    let samples: Vec<Vec<u8>> = (0..6u8)
        .map(|i| match i % 3 {
            0 => [syncframe(64, i), syncframe(200, i)].concat(),
            // an AC-3 core and what depends on it
            1 => [ac3_frame(i), syncframe(96, i), syncframe(8, i)].concat(),
            // the other byte order
            _ => syncframe(80, i)
                .chunks(2)
                .flat_map(|p| [p[1], p[0]])
                .collect(),
        })
        .collect();
    let trak = Trak::new(1, b"ec-3", &sizes(&samples), 4);
    let told = read(&first(&[trak], &[], &samples.concat()), 1);
    assert_eq!(told.faults(), []);
    assert_eq!(told.bytes, samples.concat());
    assert_eq!(told.summary.samples, 6);
}

/// The sample entries of the older format, with more fields before their
/// boxes and a zero behind them.
#[test]
fn older_sample_entries_are_read() {
    let samples = units();
    for version in [0, 1, 2] {
        let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
        let boxes = [bx(b"dmlp", &[0; 10]), vec![0; 4]].concat();
        trak.stsd = stsd(&[bx(b"mlpa", &sound(version, 1, &boxes))]);
        let file = first(&[trak], &[], &samples.concat());
        assert_eq!(read(&file, 1).bytes, samples.concat(), "{version}");
    }
    // in an `stsd` of version 1 there are none
    let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let mut entry = sound(0, 1, &bx(b"sinf", &[0; 8]));
    entry[9] = 1;
    let entry = [words(&[1]), bx(b"mlpa", &entry)].concat();
    trak.stsd = full(b"stsd", 1, 0, &entry);
    let file = first(&[trak], &[], &samples.concat());
    let demux = Demux::probe(&file[..]).unwrap();
    assert_eq!(demux.tracks()[0].unsupported, Some(Unsupported::Encrypted));
}

#[test]
fn the_list_says_what_is_in_the_file() {
    let samples = units();
    let of = sizes(&samples);
    let mut sound_track = Trak::new(300, b"mlpa", &of, 2);
    sound_track.hdlr = hdlr(b"soun", "Ses \u{1b}[31m\0rest".as_bytes());
    sound_track.in_mdia = full(b"elng", 0, 0, b"tr-TR\0");
    let edits = [1000, u32::MAX, 0x1_0000, 5000, 96, 0x1_0000];
    sound_track.edts = bx(b"edts", &table(b"elst", 2, &edits));
    let mut off = Trak::new(2, b"ac-3", &[128], 1);
    off.tkhd = full(
        b"tkhd",
        1,
        6,
        &[words(&[0, 0, 0, 0, 2]), vec![0; 60]].concat(),
    );
    // a name that begins with its length
    off.hdlr = hdlr(b"soun", b"\x05Sound");
    off.mdhd = full(
        b"mdhd",
        1,
        0,
        &words(&[0, 0, 0, 0, 44_100, 0, 0, 0x15c7_0000]),
    );
    let mut text = Trak::new(3, b"tx3g", &[], 1);
    text.hdlr = hdlr(b"sbtl", b"\0");
    text.mdhd = full(b"mdhd", 0, 0, &words(&[0, 0, 1000, 0, 0]));
    let mut data = Trak::new(4, b"tmcd", &[], 1);
    data.hdlr = hdlr(b"tmcd", b"");
    let aac = Trak::new(5, b"mp4a", &[], 1);
    let video = Trak::new(6, b"avc1", &[], 1);
    let file = first(
        &[sound_track, off, text, data, aac, video],
        &[],
        &samples.concat(),
    );
    let demux = Demux::probe(&file[..]).unwrap();
    let tracks = demux.tracks();
    let ids: Vec<u32> = tracks.iter().map(|t| t.id).collect();
    assert_eq!(ids, [300, 2, 3, 4, 5, 6]);
    let kinds: Vec<TrackKind> = tracks.iter().map(|t| t.kind).collect();
    use TrackKind::{Audio, Other, Subtitle, Video};
    assert_eq!(
        kinds,
        [Audio, Audio, Subtitle, Other(*b"tmcd"), Audio, Video]
    );
    let one = &tracks[0];
    assert_eq!(one.name.as_deref(), Some("Ses \u{1b}[31m"));
    assert_eq!((&one.language[..], one.enabled), ("tr-TR", true));
    assert_eq!(
        (&one.codec_id[..], one.codec),
        ("mlpa", Some(Codec::TrueHd))
    );
    assert_eq!(one.timescale, 48_000);
    let edits = one.edits.as_ref().unwrap();
    assert_eq!((edits.count, edits.timescale), (2, Some(1000)));
    let told: Vec<_> = edits
        .entries
        .iter()
        .map(|e| (e.duration, e.media_time, e.rate))
        .collect();
    assert_eq!(told, [(1000, None, 0x1_0000), (5000, Some(96), 0x1_0000)]);
    assert!(!demux.fragmented());
    let two = &tracks[1];
    assert_eq!((two.name.as_deref(), two.enabled), (Some("Sound"), false));
    assert_eq!((&two.language[..], two.timescale), ("eng", 44_100));
    assert_eq!((two.codec, two.edits.is_none()), (Some(Codec::Ac3), true));
    assert_eq!((&tracks[2].language[..], &tracks[2].name), ("und", &None));
    let why: Vec<Option<Unsupported>> = tracks.iter().map(|t| t.unsupported).collect();
    use Unsupported::NotAudio;
    let codec = Some(Unsupported::Codec);
    assert_eq!(
        why,
        [
            None,
            None,
            Some(NotAudio),
            Some(NotAudio),
            codec,
            Some(NotAudio)
        ]
    );
    // the key of a track that is another one by now
    let mut key = tracks[0].key();
    key.codec = Some(Codec::Eac3);
    assert!(matches!(demux.select(key), Err(Error::NoSuchTrack(k)) if k == key));
}

/// A name that begins with its length has no zero behind it, and one that
/// ends at a zero may begin with any letter.
#[test]
fn a_name_keeps_its_first_letter() {
    let long = "English (Dolby TrueHD 7.1 Atmos, Director's Cut - 48 kHz 24-bit Main)";
    assert_eq!(usize::from(long.as_bytes()[0]), long.len());
    let of = |change: &dyn Fn(&mut Trak)| {
        let mut trak = Trak::new(1, b"mlpa", &[], 1);
        change(&mut trak);
        let file = first(&[trak], &[], &[]);
        Demux::probe(&file[..]).unwrap().tracks()[0].clone()
    };
    let name = of(&|t| t.hdlr = hdlr(b"soun", &[long.as_bytes(), &[0]].concat())).name;
    assert_eq!(name.as_deref(), Some(long));
    let name = of(&|t| t.hdlr = hdlr(b"soun", &[&[69], long.as_bytes()].concat())).name;
    assert_eq!(name.as_deref(), Some(long));
    // of two the first, as with every other box of a track that is not read
    let two = of(&|t| {
        t.hdlr = hdlr(b"vide", b"one\0");
        t.in_mdia = hdlr(b"soun", b"two\0");
    });
    assert_eq!(
        (two.kind, two.name.as_deref()),
        (TrackKind::Video, Some("one"))
    );
    // a language that is none leaves that of `mdhd`, and is always a string
    // that ends at a zero
    for (tag, language) in [(&b"\0"[..], "eng"), (b"", "eng"), (b"\x02tr", "\u{2}tr")] {
        let track = of(&|t| t.in_mdia = full(b"elng", 0, 0, tag));
        assert_eq!(track.language, language);
    }
}

/// An edit of 64 bits, and more of them than are kept.
#[test]
fn a_long_edit_list_is_counted() {
    let samples = units();
    let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let entry = [
        &u64::MAX.to_be_bytes()[..],
        &(-1i64).to_be_bytes(),
        &[0, 1, 0, 0],
    ]
    .concat();
    let entry_2 = [
        &9u64.to_be_bytes()[..],
        &(1u64 << 40).to_be_bytes(),
        &[0, 2, 0, 0],
    ]
    .concat();
    let list = [words(&[100]), entry, entry_2.repeat(99)].concat();
    trak.edts = bx(b"edts", &full(b"elst", 1, 0, &list));
    let file = first(&[trak.clone()], &[], &samples.concat());
    for count in [99, 101] {
        let list = [&words(&[count]), &list[4..]].concat();
        trak.edts = bx(b"edts", &full(b"elst", 1, 0, &list));
        let file = first(&[trak.clone()], &[], &samples.concat());
        assert_eq!(harness::fault(&harness::refused(&file)), Fault::Count);
    }
    let demux = Demux::probe(&file[..]).unwrap();
    let edits = demux.tracks()[0].edits.clone().unwrap();
    assert_eq!((edits.count, edits.entries.len()), (100, limits::EDITS));
    assert_eq!(edits.entries[0].duration, u64::MAX);
    assert_eq!(edits.entries[0].media_time, None);
    assert_eq!(edits.entries[1].media_time, Some(1 << 40));
    assert_eq!(edits.entries[1].rate, 0x2_0000);
    // and the sound is all of it
    assert_eq!(read(&file, 1).bytes, samples.concat());
}

#[test]
fn chunks_have_marks_of_their_time() {
    let samples = units();
    let mut trak = Trak::new(1, b"mlpa", &sizes(&samples), 3);
    trak.stts = table(b"stts", 3, &[2, 40, 0, 9, 5, 100]);
    let file = first(std::slice::from_ref(&trak), &[], &samples.concat());
    let base = file.len() - samples.concat().len();
    let told = read(&file, 1);
    let marks: Vec<_> = told
        .marks
        .iter()
        .map(|m: &Mark| {
            (
                m.track_offset,
                m.input_offset - base as u64,
                m.time,
                m.timescale,
            )
        })
        .collect();
    assert_eq!(
        marks,
        [
            (0, 0, Some(0), 48_000),
            (348, 348, Some(180), 48_000),
            (1450, 1450, Some(480), 48_000),
        ]
    );
    let timing = &told.timing;
    assert_eq!((timing.first, timing.last), (Some(0), Some(480)));
    assert_eq!((timing.end, timing.timescale), (Some(580), 48_000));
    assert_eq!(timing.duration_ns(), Some(12_083_333));
}

/// Marks nobody takes do not pile up.
#[test]
fn only_so_many_marks_wait() {
    let samples = vec![unit(8, true, 0); limits::MARKS + 3];
    let trak = Trak::new(1, b"mlpa", &sizes(&samples), 1);
    let file = first(&[trak], &[], &samples.concat());
    let demux = Demux::probe(&file[..]).unwrap();
    let key = demux.tracks()[0].key();
    let mut reader = demux.select(key).unwrap();
    let mut out = [0; 8];
    reader.read_exact(&mut out).unwrap();
    assert_eq!(reader.take_marks().count(), 1);
    reader.read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(reader.marks_lost(), 2);
    assert_eq!(reader.take_marks().count(), limits::MARKS);
}

/// The ways a fragment can say where its samples are and how large.
#[test]
fn fragments_are_read_whatever_their_offsets_count_from() {
    let samples = units();
    let of = sizes(&samples);
    let media = samples.concat();
    let video = [0xee; 500];
    let init = |trex: &[[u32; 4]]| {
        let tracks = [Trak::new(1, b"avc1", &[], 1), Trak::new(2, b"mlpa", &[], 1)];
        first(&tracks, &mvex(trex), &[])
    };
    let both = [[1, 1, 1, 500], [2, 1, 40, 0]];
    let shared = [&video[..], &media].concat();
    // from the `moof`, by the flag
    let flagged = |base: i64| {
        vec![
            [tfhd(1, FROM_MOOF, &[]), trun(&[500], Some(0), base)].concat(),
            [
                tfhd(2, FROM_MOOF, &[]),
                tfdt(80),
                trun(&of[..3], Some(500), base),
                // behind the run before it
                trun(&of[3..], None, 0),
            ]
            .concat(),
        ]
    };
    // behind the track fragment before, whose sample is as large as `trex`
    // says
    let implied = |base: i64| {
        let count = [words(&[1]), ((base) as u32).to_be_bytes().to_vec()].concat();
        vec![
            [tfhd(1, 0, &[]), full(b"trun", 0, 1, &count)].concat(),
            [tfhd(2, 0, &[]), tfdt(80), trun(&of, None, 0)].concat(),
        ]
    };
    let told = [
        read(&[init(&both), fragment(flagged, &shared)].concat(), 2),
        read(&[init(&both), fragment(implied, &shared)].concat(), 2),
    ];
    for told in &told {
        assert_eq!(told.faults(), []);
        assert_eq!(told.bytes, media);
        assert_eq!((told.summary.samples, told.summary.fragments), (7, 1));
        assert_eq!((told.timing.first, told.timing.end), (Some(80), Some(360)));
    }
    assert_eq!((told[0].marks.len(), told[1].marks.len()), (2, 1));
    // each run by an offset of its own, which counts from the same place
    let apart = |base: i64| {
        let behind = 500 + i64::from(of[..3].iter().sum::<u32>());
        let runs = [
            trun(&of[..3], Some(500), base),
            trun(&of[3..], Some(behind), base),
        ];
        vec![[tfhd(2, FROM_MOOF, &[]), runs.concat()].concat()]
    };
    let told = read(&[init(&both), fragment(apart, &shared)].concat(), 2);
    assert!(told.clean && told.bytes == media);
    // from the beginning of the file
    let head = init(&both);
    let stated = |base: i64| {
        let first = head.len() as i64 + base + 500 - 60;
        let base = first.to_be_bytes();
        vec![[tfhd(2, 1, &base), trun(&of, Some(0), 60)].concat()]
    };
    let told = read(&[&head[..], &fragment(stated, &shared)].concat(), 2);
    assert!(told.clean && told.bytes == media);
}

#[test]
fn defaults_are_those_of_the_nearest_box_that_has_them() {
    let samples = vec![ac3_frame(1); 6];
    let trak = Trak::new(1, b"ac-3", &[], 1);
    let run = |base: i64, count: u32, flags: u32, more: &[u32]| {
        let data = [
            words(&[count]),
            (base as i32).to_be_bytes().to_vec(),
            words(more),
        ];
        full(b"trun", 0, 1 | flags, &data.concat())
    };
    // each names 128 as the size and 7 as the duration in another place
    type Traf = Box<dyn Fn(i64) -> Vec<Vec<u8>>>;
    let cases: [([u32; 4], Traf); 6] = [
        (
            [1, 1, 7, 128],
            Box::new(move |base| vec![[tfhd(1, 0, &[]), run(base, 3, 0, &[])].concat()]),
        ),
        (
            [1, 9, 1, 2],
            Box::new(move |base| {
                let head = tfhd(1, 0x3a, &words(&[1, 7, 128, 0]));
                vec![[head, run(base, 3, 0, &[])].concat()]
            }),
        ),
        (
            [1, 1, 1, 2],
            Box::new(move |base| {
                let entries = [7, 128].repeat(3);
                vec![
                    [
                        tfhd(1, 0x18, &words(&[2, 5])),
                        run(base, 3, 0x300, &entries),
                    ]
                    .concat(),
                ]
            }),
        ),
        (
            [1, 1, 7, 2],
            Box::new(move |base| {
                // and the flags of each, and an offset
                let entries = [128, 0, 1].repeat(3);
                vec![[tfhd(1, 0, &[]), run(base, 3, 0xe00, &entries)].concat()]
            }),
        ),
        (
            [1, 1, 7, 2],
            Box::new(move |base| {
                // the flags of the first sample too: both are passed over
                let entries = [&[0][..], &[128, 0].repeat(3)].concat();
                vec![[tfhd(1, 0, &[]), run(base, 3, 0x604, &entries)].concat()]
            }),
        ),
        (
            [1, 1, 7, 2],
            Box::new(move |base| {
                // or those of the first sample, before the entries
                let entries = [0, 128, 128, 128];
                vec![[tfhd(1, 0, &[]), run(base, 3, 0x204, &entries)].concat()]
            }),
        ),
    ];
    for (trex, traf) in cases {
        let init = first(std::slice::from_ref(&trak), &mvex(&[trex]), &[]);
        let one = fragment(&traf, &samples[..3].concat());
        // what one track fragment says is not said of the next
        let told = read(&[init, one.clone(), bx(b"styp", &[0; 8]), one].concat(), 1);
        assert_eq!(told.faults(), []);
        assert_eq!(told.bytes, samples.concat(), "{trex:?}");
        assert_eq!(told.summary.fragments, 2);
        assert_eq!(told.timing.end, Some(42), "{trex:?}");
        assert_eq!(told.summary.unknown_boxes, 0);
    }
}

/// A track that has no `trex` and says all of its fragment itself: where the
/// one behind it begins is known.
#[test]
fn a_track_without_defaults_does_not_hide_the_one_behind_it() {
    let samples = units();
    let media = [vec![0xee; 500], samples.concat()].concat();
    let tracks = [Trak::new(1, b"avc1", &[], 1), Trak::new(2, b"mlpa", &[], 1)];
    let init = first(&tracks, &mvex(&[[2, 1, 40, 0]]), &[]);
    let run = |base: i64| full(b"trun", 0, 1, &words(&[1, base as u32]));
    let ours = [tfhd(2, 0, &[]), trun(&sizes(&samples), None, 0)].concat();
    type Traf<'a> = &'a dyn Fn(i64) -> Vec<u8>;
    let cases: [Traf; 5] = [
        &|base| [tfhd(1, FROM_MOOF, &[]), trun(&[500], Some(0), base)].concat(),
        &|base| {
            let head = tfhd(1, 1, &(init.len() as u64).to_be_bytes());
            [head, trun(&[500], Some(0), base)].concat()
        },
        &|base| [tfhd(1, 0x10, &words(&[500])), run(base)].concat(),
        // flags of the first sample, and of each
        &|base| {
            let data = words(&[1, base as u32, 0, 500, 0]);
            let run = full(b"trun", 0, SIZE | 0x405, &data);
            [tfhd(1, 0, &[]), run].concat()
        },
        // a run of nothing, whose size would not be known
        &|base| {
            let none = full(b"trun", 0, 0, &words(&[0]));
            [tfhd(1, 0, &[]), trun(&[500], Some(0), base), none].concat()
        },
    ];
    for (i, video) in cases.iter().enumerate() {
        let file = fragment(|base| vec![video(base), ours.clone()], &media);
        let told = read(&[&init[..], &file].concat(), 2);
        assert_eq!(told.faults(), [], "{i}");
        assert!(told.bytes == samples.concat(), "{i}");
    }
}

/// Samples in `moov`, and fragments behind them; time goes on.
#[test]
fn fragments_go_on_where_the_tables_end() {
    let samples = units();
    let of = sizes(&samples);
    let trak = Trak::new(1, b"mlpa", &of[..4], 2);
    let traf = |base| vec![[tfhd(1, FROM_MOOF, &[]), trun(&of[4..], Some(0), base)].concat()];
    let defaults = mvex(&[[1, 1, 40, 0]]);
    let media = samples[..4].concat();
    let behind = fragment(traf, &samples[4..].concat());
    // a fragment that is not of the track is passed over
    let other = fragment(
        |base| vec![[tfhd(9, 0, &[]), trun(&[4], Some(0), base)].concat()],
        &[0; 4],
    );
    for file in [
        first(std::slice::from_ref(&trak), &defaults, &media),
        last(std::slice::from_ref(&trak), &defaults, &media),
    ] {
        let told = read(
            &[&file[..], &other, &behind, &bx(b"mfra", &[0; 30])].concat(),
            1,
        );
        assert_eq!(told.faults(), []);
        assert_eq!(told.bytes, samples.concat());
        assert_eq!(told.timing.end, Some(280));
        assert_eq!((told.timing.anomaly_count, told.summary.fragments), (0, 1));
    }
}

/// Where the track is in the file: it never goes back, and a list of tracks
/// at the end is no place of it.
#[test]
fn the_place_in_the_file_goes_forward() {
    let samples = units();
    let media = samples.concat();
    let trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let file = [last(&[trak], &[], &media), bx(b"free", &[0; 100])].concat();
    let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
    let key = demux.tracks()[0].key();
    let mut reader = demux.select(key).unwrap();
    assert_eq!(reader.input_offset(), ftyp().len() as u64);
    let mut before = 0;
    let mut out = [0; 50];
    while reader.read(&mut out).unwrap() > 0 {
        assert!(reader.input_offset() >= before);
        before = reader.input_offset();
    }
    assert_eq!(reader.input_offset(), file.len() as u64);
}

/// An input that does not begin at its own beginning.
#[test]
fn offsets_count_from_where_the_input_stood() {
    let samples = units();
    let trak = Trak::new(1, b"mlpa", &sizes(&samples), 2);
    let file = [vec![9; 11], last(&[trak], &[], &samples.concat())].concat();
    let mut input = Cursor::new(&file);
    input.set_position(11);
    let demux = Demux::probe_seekable(input).unwrap();
    let key = demux.tracks()[0].key();
    let mut bytes = Vec::new();
    demux.select(key).unwrap().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, samples.concat());
}

/// A pipe holds the tables of the tracks that can be read, and of no other.
#[test]
fn a_pipe_holds_only_so_much_of_the_tables() {
    let count = limits::TABLES as usize / 4 / 2;
    let silent = |id, codec| {
        // of a size nobody asks for: no media data are there
        Trak::new(id, codec, &vec![8; count], count)
    };
    let samples = units();
    let ours = Trak::new(9, b"mlpa", &sizes(&samples), 2);
    // the tables of video and of a codec that is not read cost nothing
    let (video, other) = (silent(1, b"avc1"), silent(2, b"mp4a"));
    let sound = silent(3, b"mlpa");
    let file = first(
        &[
            video,
            other.clone(),
            other_id(other, 4),
            sound.clone(),
            ours.clone(),
        ],
        &[],
        &samples.concat(),
    );
    let demux = Demux::probe(&file[..]).unwrap();
    let key = demux.tracks()[4].key();
    assert!(demux.select(key).is_ok());
    // two that can be read are too much together: the second is not there
    let file = first(
        &[sound.clone(), other_id(sound, 5), ours],
        &[],
        &samples.concat(),
    );
    for (index, held) in [(0, true), (1, false), (2, true)] {
        let demux = Demux::probe(&file[..]).unwrap();
        let track = demux.tracks()[index].clone();
        assert_eq!(track.unsupported, None);
        let selected = demux.select(track.key());
        match selected {
            Ok(_) => assert!(held, "{index}"),
            Err(Error::TablesTooLarge { track: id }) => assert!(!held && id == track.id),
            Err(e) => panic!("{e}"),
        }
        let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
        assert!(demux.select(track.key()).is_ok());
    }
}

/// A track of whose tables one is too large takes no room from the others.
#[test]
fn tables_that_are_not_all_held_take_no_room() {
    let count = 10 << 18;
    let sizes_of = |count: usize| stsz(&vec![8; count]);
    let mut large = Trak::new(1, b"mlpa", &[], 1);
    large.sizes = sizes_of(count);
    large.offsets = vec![0; count];
    let mut one = Trak::new(2, b"mlpa", &[], 1);
    one.sizes = sizes_of(8 << 18);
    let samples = units();
    let ours = Trak::new(3, b"mlpa", &sizes(&samples), 2);
    let file = first(&[large, one, ours], &[], &samples.concat());
    let selected = |index: usize| {
        let demux = Demux::probe(&file[..]).unwrap();
        let key = demux.tracks()[index].key();
        demux.select(key).map(|_| ()).unwrap_err()
    };
    assert!(matches!(selected(0), Error::TablesTooLarge { track: 1 }));
    // held, and then found to contradict each other
    assert_eq!(harness::fault(&selected(1)), Fault::SampleTables);
}

fn other_id(mut trak: Trak, id: u32) -> Trak {
    trak.tkhd = tkhd(id);
    trak
}
