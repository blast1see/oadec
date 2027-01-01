//! Damaged and hostile files, by the eleven classes of `docs/matroska.md`.
//! What holds of every one: no panic, no time or memory by a length the file
//! states, no byte that is not a frame's, and an answer that says what
//! happened.

mod common;
mod harness;

use std::cell::Cell;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::*;
use harness::{Pieces, Told, fault, open, read, refused};
use oadec_mkv::{AnomalyKind, Demux, Error, Fault, Unsupported, limits};

const SOUND: &[&[u8]] = &[b"first", b"second", b"third"];

fn ac3() -> Vec<u8> {
    track(1, AUDIO, "A_AC3", &[])
}

fn plain(data: &[u8]) -> Vec<u8> {
    simple(1, 0, Lacing::None, &[data])
}

/// A file of one AC-3 track with `middle` between two sound blocks of a
/// cluster, and a sound cluster after it.
fn around(middle: &[u8]) -> Told {
    let first = cluster(0, &[plain(SOUND[0]), middle.to_vec(), plain(SOUND[1])]);
    read(&file(&[ac3()], &[first, cluster(9, &[plain(SOUND[2])])]), 1)
}

/// The same with a raw first cluster.
fn segment(body: &[Vec<u8>]) -> Vec<u8> {
    [ebml(), el(SEGMENT, &body.concat())].concat()
}

/// What refuses a file whose `Tracks` is `tracks`.
fn refused_tracks(tracks: &[u8]) -> Fault {
    let body = [info(1_000_000), tracks.to_vec(), cluster(0, &[plain(b"x")])];
    fault(&refused(&segment(&body)))
}

/// Runs `check` and holds it to a time that no work by a stated length fits.
fn soon<T>(check: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = check();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    out
}

// 1. Ids and sizes.

#[test]
fn an_id_or_size_that_is_none_costs_the_cluster_it_is_in() {
    for (bytes, want) in [
        (&[0u8; 9][..], Fault::Id),
        (&[0x08, 1, 1, 1, 1, 0x80], Fault::Id),
        (&[0xec, 0x00, 1, 1, 1, 1, 1, 1, 1, 1], Fault::Size),
    ] {
        let told = around(bytes);
        assert_eq!(told.faults(), [want], "{bytes:x?}");
        // the block before it, and the next cluster
        assert_eq!(told.bytes, [SOUND[0], SOUND[2]].concat());
        assert_eq!(told.summary.damages, 1);
    }
    // before the tracks there is nothing to go on to
    let bad = segment(&[vec![0; 20], el(TRACKS, &ac3())]);
    assert_eq!(fault(&refused(&bad)), Fault::Id);
    assert_eq!(refused_tracks(&el(TRACKS, &[0; 20])), Fault::Id);
}

#[test]
fn an_element_past_the_end_of_its_parent_is_not_followed() {
    for past in [
        el_sized(SIMPLE_BLOCK, 5_000, &[]),
        el_sized(VOID, (1 << 56) - 2, &[]),
        el_sized(BLOCK_GROUP, 100_000, &[]),
    ] {
        let told = around(&past);
        assert_eq!(told.faults(), [Fault::PastParent]);
        assert_eq!(told.bytes, [SOUND[0], SOUND[2]].concat());
    }
    // a header the end of its parent goes through
    let short = cluster(0, &[plain(SOUND[0]), vec![0xa3, 0x40]]);
    let told = read(&file(&[ac3()], &[short, cluster(9, &[plain(SOUND[2])])]), 1);
    assert_eq!(told.faults(), [Fault::PastParent]);
    assert_eq!(told.bytes, [SOUND[0], SOUND[2]].concat());
    let inner = el_sized(0xae, 100, &[0; 3]);
    assert_eq!(refused_tracks(&el(TRACKS, &inner)), Fault::PastParent);
    // a cluster past the end of the Segment has nothing behind it
    let body = [
        info(1_000_000),
        el(TRACKS, &ac3()),
        cluster(0, &[plain(SOUND[0])]),
        el_sized(CLUSTER, 1 << 40, &plain(SOUND[1])),
    ];
    let told = read(&segment(&body), 1);
    assert_eq!(told.bytes, SOUND[0]);
    assert!(!told.clean);
    assert_eq!(fault(&told.errors[0]), Fault::PastParent);
}

/// 200 bytes that state 2^56: the end comes at once.
#[test]
fn a_size_beyond_the_input_is_a_cut_and_not_a_wait() {
    let huge = (1 << 56) - 2;
    for id in [VOID, TRACKS, 0x4abc] {
        let body = el_sized(id, huge, &[0xec; 100]);
        let file = [ebml(), el_unknown(SEGMENT, &body)].concat();
        let error = soon(|| refused(&file));
        if id == TRACKS {
            assert_eq!(fault(&error), Fault::MetadataTooLarge);
        } else {
            let end = file.len() as u64;
            assert!(matches!(error, Error::Cut { offset } if offset == end));
        }
    }
}

// 2. Unknown sizes.

#[test]
fn only_a_segment_and_a_cluster_may_be_of_unknown_size() {
    for id in [SIMPLE_BLOCK, VOID, BLOCK_GROUP, TIMESTAMP, 0x4abc] {
        let told = around(&el_unknown(id, &[]));
        assert_eq!(told.faults(), [Fault::UnknownSize], "{id:x}");
        assert_eq!(told.bytes, [SOUND[0], SOUND[2]].concat());
    }
    assert_eq!(
        refused_tracks(&el_unknown(TRACKS, &ac3())),
        Fault::UnknownSize
    );
    assert_eq!(
        refused_tracks(&el(TRACKS, &el_unknown(0xae, &ac3()))),
        Fault::UnknownSize
    );
    let header = [el_unknown(0x1a45_dfa3, &[]), el(SEGMENT, &[])].concat();
    assert_eq!(fault(&refused(&header)), Fault::UnknownSize);
    // in a cluster of unknown size nothing says where to go on
    let open = el_unknown(
        CLUSTER,
        &[uint(TIMESTAMP, 0), plain(SOUND[0]), el_unknown(VOID, &[])].concat(),
    );
    let told = read(&file(&[ac3()], &[open]), 1);
    assert!(!told.clean && told.bytes == SOUND[0]);
    assert_eq!(fault(&told.errors[0]), Fault::UnknownSize);
}

// 3. Nesting.

#[test]
fn elements_nested_where_none_belong_are_refused_at_the_first() {
    let mut clusters = plain(b"deep");
    for _ in 0..10_000 {
        clusters = el(CLUSTER, &clusters);
    }
    let told = soon(|| read(&file(&[ac3()], &[clusters]), 1));
    assert_eq!(told.faults(), [Fault::Misplaced]);
    assert_eq!(told.bytes, b"");

    let mut nested = Vec::new();
    for _ in 0..100 {
        nested = el(ENCODINGS, &nested);
    }
    let deep = track(1, AUDIO, "A_AC3", &nested);
    assert_eq!(refused_tracks(&el(TRACKS, &deep)), Fault::Misplaced);
    // empty ones one after another are no nesting, and one too many at two
    let wide = track(1, AUDIO, "A_AC3", &el(ENCODINGS, &[]).repeat(10_000));
    let error = soon(|| open(&file(&[wide], &[]), 1).unwrap_err());
    let why = Unsupported::Repeated;
    assert!(matches!(error, Error::Unsupported { why: w, .. } if w == why));
    // a Segment in Tracks, a TrackEntry in the Segment, a block in no cluster
    for misplaced in [
        el(TRACKS, &el(SEGMENT, &[])),
        ac3(),
        plain(b"x"),
        el(0x4255, b"x"),
    ] {
        assert_eq!(refused_tracks(&misplaced), Fault::Misplaced);
    }
    // a block of a group outside one
    let told = around(&el(BLOCK, &block(1, 0, Lacing::None, &[b"x"])));
    assert_eq!(told.faults(), [Fault::Misplaced]);
}

/// Ten thousand open clusters each end the one before, as the format has it.
#[test]
fn clusters_of_unknown_size_do_not_nest() {
    let one = el_unknown(CLUSTER, &plain(b"."));
    let told = soon(|| read(&file(&[ac3()], &[one.repeat(10_000)]), 1));
    assert!(told.clean);
    assert_eq!(told.bytes, vec![b'.'; 10_000]);
}

// 4. Lacing.

#[test]
fn a_block_whose_laces_do_not_fit_it_gives_nothing_and_costs_nothing_else() {
    let head = |flags: u8, rest: &[u8]| {
        let data = [&[0x81, 0, 0, flags], rest].concat();
        el(SIMPLE_BLOCK, &data)
    };
    for (what, block, want) in [
        (
            "a Xiph size that is not there",
            head(2, &[1]),
            Fault::BlockHeader,
        ),
        (
            "1000 bytes of 0xff",
            head(2, &[&[1][..], &[0xff; 1000]].concat()),
            Fault::BlockHeader,
        ),
        (
            "a Xiph frame past the block",
            head(2, &[1, 9, 0, 0]),
            Fault::Lacing,
        ),
        (
            "Xiph frames past it together",
            head(2, &[2, 3, 3, 0, 0, 0, 0, 0]),
            Fault::Lacing,
        ),
        (
            "a fixed size with a rest",
            head(4, &[2, 0, 0, 0, 0]),
            Fault::Lacing,
        ),
        (
            "an EBML frame past the block",
            head(6, &[1, 0x89, 0, 0]),
            Fault::Lacing,
        ),
        (
            "an EBML size below nothing",
            head(6, &[2, 0x82, 0x80, 0, 0, 0, 0]),
            Fault::Lacing,
        ),
        (
            "an EBML size of nine bytes",
            head(6, &[1, 0, 0]),
            Fault::BlockHeader,
        ),
        (
            "an EBML size of 2^56",
            head(6, &[2, 1, 255, 255, 255, 255, 255, 255, 255, 0x80]),
            Fault::Lacing,
        ),
        ("no frame count", head(2, &[]), Fault::BlockHeader),
        (
            "three bytes",
            el(SIMPLE_BLOCK, &[0x81, 0, 0]),
            Fault::BlockHeader,
        ),
        ("one byte", el(SIMPLE_BLOCK, &[0x81]), Fault::BlockHeader),
        ("no bytes", el(SIMPLE_BLOCK, &[]), Fault::BlockHeader),
        (
            "half a number",
            el(SIMPLE_BLOCK, &[0x40]),
            Fault::BlockHeader,
        ),
    ] {
        // the same data in a BlockGroup: behind an id of one byte and a size
        // of one, or of two
        let data = &block[if block.len() > 129 { 3 } else { 2 }..];
        let parts = [el(BLOCK, data), uint(BLOCK_DURATION, 1)];
        let group = el(BLOCK_GROUP, &parts.concat());
        for block in [block, group] {
            let told = around(&block);
            assert_eq!(told.faults(), [want], "{what}");
            assert_eq!(told.bytes, SOUND.concat(), "{what}");
            assert_eq!(told.summary.frames, 3);
            assert_eq!(told.summary.damages, 1);
        }
    }
}

/// The error comes after the bytes before it and not in their place.
#[test]
fn bytes_come_before_the_error_behind_them() {
    let bad = el(SIMPLE_BLOCK, &[0x81, 0, 0, 4, 1, 0]);
    let odd = el(SIMPLE_BLOCK, &[0x81, 0, 0, 4, 1, 0, 0, 0]);
    let blocks = [plain(SOUND[0]), odd, bad, plain(SOUND[1])];
    let file = file(&[ac3()], &[cluster(0, &blocks)]);
    let demux = Demux::probe(&file[..]).unwrap();
    let key = demux.tracks()[0].key();
    let mut reader = demux.select(key).unwrap();
    let mut out = [0; 100];
    assert_eq!(reader.read(&mut out).unwrap(), 5);
    assert_eq!(reader.read(&mut []).unwrap(), 0);
    for _ in 0..2 {
        let error = reader.read(&mut out).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(fault(Error::of(&error).unwrap()), Fault::Lacing);
        assert!(reader.ending().is_none());
    }
    assert_eq!(reader.read(&mut out).unwrap(), 6);
    assert_eq!(&out[..6], SOUND[1]);
    assert_eq!(reader.read(&mut out).unwrap(), 0);
    assert_eq!(reader.summary().damages, 2);
}

// 5. Content encodings.

fn encoded(encodings: &[Vec<u8>]) -> Vec<u8> {
    el(ENCODINGS, &encodings.concat())
}

fn compressed(algo: u64) -> Vec<u8> {
    el(ENCODING, &el(0x5034, &uint(0x4254, algo)))
}

fn strips(scope: u64, prefix: &[u8]) -> Vec<u8> {
    let settings = el(0x5034, &[uint(0x4254, 3), el(0x4255, prefix)].concat());
    el(ENCODING, &[uint(0x5032, scope), settings].concat())
}

#[test]
fn a_track_that_would_have_to_be_unpacked_is_refused_by_name() {
    let encrypted = el(ENCODING, &[uint(0x5033, 1), el(0x5035, &[])].concat());
    for (encodings, why) in [
        (vec![encrypted.clone()], Unsupported::Encrypted),
        (vec![compressed(0)], Unsupported::Compressed(0)),
        (vec![compressed(1)], Unsupported::Compressed(1)),
        (vec![compressed(2)], Unsupported::Compressed(2)),
        (vec![compressed(9)], Unsupported::Compressed(9)),
        // the defaults of the standard are compression, by zlib
        (vec![el(ENCODING, &[])], Unsupported::Compressed(0)),
        (
            vec![strips(1, b"a"), encrypted.clone()],
            Unsupported::Encrypted,
        ),
        (vec![el(ENCODING, &uint(0x5033, 2))], Unsupported::Encoding),
        (vec![strips(4, b"a")], Unsupported::Encoding),
        (vec![strips(0, b"a")], Unsupported::Encoding),
        (
            vec![strips(1, b"a"), strips(1, b"b")],
            Unsupported::Encoding,
        ),
        (
            vec![strips(1, &[7; limits::STRIPPED + 1])],
            Unsupported::StrippedTooLong,
        ),
        (
            vec![strips(1, &vec![7; 1 << 20])],
            Unsupported::StrippedTooLong,
        ),
    ] {
        let tracks = [
            track(1, AUDIO, "A_EAC3", &encoded(&encodings)),
            track(2, AUDIO, "A_AC3", &[]),
        ];
        let blocks = [
            simple(1, 0, Lacing::None, &[b"packed"]),
            simple(2, 0, Lacing::None, &[b"plain"]),
        ];
        let file = file(&tracks, &[cluster(0, &blocks)]);
        let error = open(&file, 1).unwrap_err();
        assert!(
            matches!(error, Error::Unsupported { track: 1, why: w } if w == why),
            "{why:?}: {error}"
        );
        // and is no matter to the track beside it
        assert_eq!(read(&file, 2).bytes, b"plain");
    }
    // the most that is put back
    let most = encoded(&[strips(1, &[7; limits::STRIPPED])]);
    let blocks = [simple(1, 0, Lacing::Fixed, &[&[1; 512][..]; 256])];
    let track = track(1, AUDIO, "A_EAC3", &most);
    let told = read(&file(&[track], &[cluster(0, &blocks)]), 1);
    assert_eq!(told.bytes.len(), 256 * (limits::STRIPPED + 512));
}

/// A long header before each of many short frames is the one way to make
/// much out of little: a frame has to hold an eighth of what goes before it.
#[test]
fn a_stripped_header_without_a_frame_is_not_multiplied() {
    let empty: [&[u8]; 256] = [&[]; 256];
    for header in [16, limits::STRIPPED] {
        let track = track(1, AUDIO, "A_EAC3", &stripping(&vec![7; header]));
        let least = vec![1; header / limits::STRIPPED_RATIO as usize];
        let less = &least[1..];
        let blocks = [
            simple(1, 0, Lacing::Fixed, &empty),
            simple(1, 0, Lacing::Fixed, &[less; 256]),
            simple(1, 0, Lacing::None, &[b""]),
            simple(1, 0, Lacing::None, &[less]),
            // one frame of a lace is enough, and nothing comes of the others
            simple(1, 0, Lacing::Xiph, &[&least, less]),
            simple(1, 0, Lacing::Ebml, &[less, &least, &least]),
            simple(1, 0, Lacing::None, &[&least]),
        ];
        let told = read(&file(&[track], &[cluster(0, &blocks)]), 1);
        assert_eq!(told.faults(), [Fault::StrippedFrame; 6]);
        assert_eq!(told.bytes, [vec![7; header], least].concat());
    }
    // without one an empty frame is no bytes
    let blocks = [simple(1, 0, Lacing::Fixed, &empty), plain(b"b")];
    let told = read(&file(&[ac3()], &[cluster(0, &blocks)]), 1);
    assert!(told.clean && told.errors.is_empty());
    assert_eq!((told.bytes, told.summary.frames), (b"b".to_vec(), 257));
}

/// Of an element that may be there once the second does not undo what the
/// first one said, nor the first the second: the track is refused, and
/// the one beside it is not.
#[test]
fn an_element_that_is_there_twice_lifts_no_refusal() {
    let twice = |a: Vec<u8>, b: Vec<u8>| [a, b].concat();
    let encrypted = el(ENCODING, &[uint(0x5033, 1), el(0x5035, &[])].concat());
    let compression = |algo: u64| el(0x5034, &uint(0x4254, algo));
    let encoding = |parts: Vec<u8>| encoded(&[el(ENCODING, &parts)]);
    let stripping = |more: Vec<u8>| encoding(twice(compression(3), more));
    let inner = |parts: Vec<u8>| encoding(el(0x5034, &parts));
    for (what, first, second) in [
        ("ContentEncodings", encoded(&[encrypted]), encoded(&[])),
        (
            "CodecPrivate",
            el(0x63a2, &vec![0; 300 << 10]),
            el(0x63a2, b"tiny"),
        ),
        ("CodecID", el(0x86, b"A_OPUS"), vec![]),
        ("TrackUID", uint(0x73c5, 5), vec![]),
        ("TrackType", uint(0x83, AUDIO), vec![]),
        ("TrackNumber", uint(0xd7, 7), uint(0xd7, 1)),
        ("Language", el(0x22_b59c, b""), el(0x22_b59c, b"")),
    ] {
        for extra in [twice(first.clone(), second.clone()), twice(second, first)] {
            // the entry has a CodecID of its own, which stands last
            let entry = [
                extra,
                uint(0xd7, 1),
                uint(0x73c5, 1001),
                uint(0x83, AUDIO),
                el(0x86, b"A_AC3"),
            ];
            refused_as_repeated(what, &el(0xae, &entry.concat()));
        }
    }
    for (what, encodings) in [
        (
            "Compression",
            encoding(twice(compression(0), compression(3))),
        ),
        (
            "Compression",
            encoding(twice(compression(3), compression(0))),
        ),
        ("Scope", stripping(twice(uint(0x5032, 1), uint(0x5032, 2)))),
        ("Type", stripping(twice(uint(0x5033, 1), uint(0x5033, 0)))),
        ("Order", stripping(twice(uint(0x5031, 1), uint(0x5031, 0)))),
        ("Encryption", stripping(el(0x5035, &[]).repeat(2))),
        ("Algo", inner(twice(uint(0x4254, 0), uint(0x4254, 3)))),
        (
            "Settings",
            inner([uint(0x4254, 3), el(0x4255, &[7; 5000]), el(0x4255, b"")].concat()),
        ),
    ] {
        refused_as_repeated(what, &track(1, AUDIO, "A_AC3", &encodings));
    }
    // what goes for the whole file refuses it
    let scales = [uint(TIMESTAMP_SCALE, 7), uint(TIMESTAMP_SCALE, 9)].concat();
    let body = [el(INFO, &scales), el(TRACKS, &ac3())];
    assert_eq!(fault(&refused(&segment(&body))), Fault::Repeated);
    let types = [el(0x4282, b"mkv"), el(0x4282, b"matroska")].concat();
    let head = [el(0x1a45_dfa3, &types), el(SEGMENT, &el(TRACKS, &ac3()))];
    assert_eq!(fault(&refused(&head.concat())), Fault::Repeated);
}

fn refused_as_repeated(what: &str, entry: &[u8]) {
    let blocks = [
        simple(1, 0, Lacing::None, &[b"lost"]),
        simple(2, 0, Lacing::None, &[b"sound"]),
    ];
    let tracks = [entry.to_vec(), track(2, AUDIO, "A_AC3", &[])];
    let file = file(&tracks, &[cluster(0, &blocks)]);
    let error = open(&file, 1).unwrap_err();
    let why = Unsupported::Repeated;
    assert!(
        matches!(error, Error::Unsupported { why: w, .. } if w == why),
        "{what}: {error}"
    );
    assert_eq!(read(&file, 2).bytes, b"sound", "{what}");
}

#[test]
fn codec_data_have_a_limit_for_the_track_that_is_read() {
    let private = |len: usize| el(0x63a2, &vec![0; len]);
    let most = limits::CODEC_PRIVATE;
    let tracks = [
        track(1, AUDIO, "A_AC3", &private(most)),
        track(2, AUDIO, "A_AC3", &private(most + 1)),
        track(3, VIDEO, "V_VP9", &private(most + 1)),
    ];
    let file = file(&tracks, &[]);
    assert!(open(&file, 1).is_ok());
    let error = open(&file, 2).unwrap_err();
    let why = Unsupported::CodecPrivateTooLarge;
    assert!(matches!(error, Error::Unsupported { why: w, .. } if w == why));
}

// 6. SeekHead and Cues.

fn seek(id: u32, at: u64) -> Vec<u8> {
    let position = el(0x53ac, &at.to_be_bytes());
    el(0x4dbb, &[el(0x53ab, &id.to_be_bytes()), position].concat())
}

/// A file without `Tracks` whose `SeekHead` is `seeks`, read as a file.
fn sought(seeks: &[u8], after: &[u8]) -> Error {
    let body = [
        el(SEEK_HEAD, seeks),
        cluster(0, &[plain(b"x")]),
        after.to_vec(),
    ];
    let file = segment(&body);
    soon(|| Demux::probe_seekable(Cursor::new(&file)).unwrap_err())
}

#[test]
fn seek_heads_that_lead_nowhere_come_to_an_end() {
    let len = el(SEEK_HEAD, &seek(SEEK_HEAD, 0)).len() as u64;
    let next = len + cluster(0, &[plain(b"x")]).len() as u64;
    for (seeks, after) in [
        // to itself, to one that leads back, and to one after another
        (seek(SEEK_HEAD, 0), vec![]),
        (seek(SEEK_HEAD, next), el(SEEK_HEAD, &seek(SEEK_HEAD, 0))),
        (
            seek(SEEK_HEAD, next),
            (1..50)
                .flat_map(|i| el(SEEK_HEAD, &seek(SEEK_HEAD, next + i * len)))
                .collect(),
        ),
        // out of the file, past any number, and to something else
        (seek(TRACKS, 1 << 40), vec![]),
        (seek(TRACKS, u64::MAX), vec![]),
        (seek(TRACKS, len), vec![]),
        (seek(TRACKS, 1), vec![]),
        // an id longer than any, a position longer than any number
        (
            el(0x4dbb, &[el(0x53ab, &[0; 9]), el(0x53ac, &[])].concat()),
            vec![],
        ),
        // one that is too large to follow
        (seek(TRACKS, 0).repeat(100_000), vec![]),
    ] {
        assert_eq!(fault(&sought(&seeks, &after)), Fault::NoTracks);
    }
    // the sixteenth place is visited and the seventeenth is not
    let tracks = el(TRACKS, &ac3());
    for (before, found) in [(15, true), (16, false)] {
        let len = el(SEEK_HEAD, &seek(TRACKS, 0).repeat(before + 1)).len();
        let next = (len + cluster(0, &[plain(b"x")]).len()) as u64;
        let wrong = (1..=before as u64).map(|at| seek(TRACKS, at));
        let seeks: Vec<u8> = wrong.chain([seek(TRACKS, next)]).flatten().collect();
        let body = [
            el(SEEK_HEAD, &seeks),
            cluster(0, &[plain(b"x")]),
            tracks.clone(),
        ];
        let demux = Demux::probe_seekable(Cursor::new(segment(&body)));
        assert_eq!(demux.is_ok(), found, "{before}");
    }
}

/// Two `SeekHead`s may stand before `Tracks`, not three.
#[test]
fn a_seek_head_is_followed_over_two_levels() {
    let len = el(SEEK_HEAD, &seek(SEEK_HEAD, 0)).len() as u64;
    let next = len + cluster(0, &[plain(b"x")]).len() as u64;
    for levels in 1..=3 {
        let mut body = vec![
            el(SEEK_HEAD, &seek(SEEK_HEAD, next)),
            cluster(0, &[plain(b"x")]),
        ];
        for level in 2..=levels {
            let id = if level == levels { TRACKS } else { SEEK_HEAD };
            body.push(el(SEEK_HEAD, &seek(id, next + (level - 1) * len)));
        }
        if levels == 1 {
            body[0] = el(SEEK_HEAD, &seek(TRACKS, next));
        }
        body.push(el(TRACKS, &ac3()));
        let demux = Demux::probe_seekable(Cursor::new(segment(&body)));
        assert_eq!(demux.is_ok(), levels <= 2, "{levels}");
    }
}

/// A `SeekHead` is advice: one that is damaged, or leads to a damaged
/// `Info`, does not keep a file from being read.
#[test]
fn damage_a_file_can_be_read_without_does_not_refuse_it() {
    let tail = [el(TRACKS, &ac3()), cluster(0, &[plain(b"sound")])].concat();
    let broken = el(SEEK_HEAD, &el_sized(0x4dbb, 99, &[0; 9]));
    let told = read(&segment(&[broken, tail.clone()]), 1);
    assert!(told.clean && told.bytes == b"sound");
    let at = (el(SEEK_HEAD, &seek(INFO, 0)).len() + tail.len()) as u64;
    let body = [el(SEEK_HEAD, &seek(INFO, at)), tail, info(0)];
    let demux = Demux::probe_seekable(Cursor::new(segment(&body))).unwrap();
    assert_eq!(demux.timestamp_scale_ns(), None);
    // the list itself is not advice
    let len = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    let next = len + cluster(0, &[plain(b"x")]).len() as u64;
    let error = sought(&seek(TRACKS, next), &el(TRACKS, &[0; 4]));
    assert_eq!(fault(&error), Fault::Id);
}

/// A file that is cut in what a `SeekHead` leads to is read up to there, as
/// a pipe reads it, and the cut is said where a track gets to it. What the
/// `SeekHead` names besides is still visited.
#[test]
fn a_cut_behind_a_seek_head_is_met_at_the_end_of_the_track() {
    let sound = cluster(0, &[plain(b"sound")]);
    let tracks = el(TRACKS, &ac3());
    let one = el(SEEK_HEAD, &seek(INFO, 0)).len() as u64;
    let two = el(SEEK_HEAD, &seek(INFO, 0).repeat(2)).len() as u64;
    let behind = (tracks.len() + sound.len()) as u64;
    let open_ended = |body: &[Vec<u8>]| [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
    // little that is missing, more than is read ahead, and all that is left
    // for metadata: `Tracks` may still have that
    let rest = limits::METADATA - (ebml().len() as u64 - 5);
    for (id, size) in [INFO, SEEK_HEAD]
        .into_iter()
        .flat_map(|id| [16, 60_000, 1 << 20, rest].map(|size| (id, size)))
    {
        let cut = el_sized(id, size, &[0x2a, 0xd7]);
        let front = [
            el(SEEK_HEAD, &seek(id, one + behind)),
            tracks.clone(),
            sound.clone(),
            cut.clone(),
        ];
        let seeks = [
            seek(id, two + behind),
            seek(TRACKS, two + sound.len() as u64),
        ];
        let back = [
            el(SEEK_HEAD, &seeks.concat()),
            sound.clone(),
            tracks.clone(),
            cut,
        ];
        for file in [open_ended(&front), open_ended(&back)] {
            let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
            assert_eq!(demux.timestamp_scale_ns(), None);
            let told = read(&file, 1);
            assert_eq!(told.bytes, b"sound");
            assert_eq!(told.cut_at(), file.len() as u64);
        }
        // the pipe that is held to the same answer did open
        assert!(Demux::probe(&open_ended(&front)[..]).is_ok());
    }
}

/// An input that says it is as long as an offset can be, and has an element
/// at its very end, behind others as long as one can be.
#[test]
fn an_offset_that_would_run_over_is_no_place() {
    struct Endless {
        head: Vec<u8>,
        at: u64,
        reached: Rc<Cell<bool>>,
    }
    const LAST: u64 = u64::MAX - 5;
    impl Read for Endless {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let from = (self.at as usize).min(self.head.len());
            let far = if self.at >= LAST {
                self.reached.set(true);
                vec![0x15, 0x49, 0xa9, 0x66, 1, 0, 0, 0, 0, 0, 0, 1]
            } else {
                let size = (LAST - self.at).saturating_sub(9).min((1 << 56) - 2);
                [&[0xec][..], &(1 << 56 | size).to_be_bytes(), &[0; 3]].concat()
            };
            let bytes = if self.at >= self.head.len() as u64 {
                &far
            } else {
                &self.head[from..]
            };
            let n = bytes.len().min(out.len());
            out[..n].copy_from_slice(&bytes[..n]);
            self.at = self.at.saturating_add(n as u64);
            Ok(n)
        }
    }
    impl Seek for Endless {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.at = match to {
                SeekFrom::Start(at) => at,
                SeekFrom::End(_) => u64::MAX,
                SeekFrom::Current(_) => self.at,
            };
            Ok(self.at)
        }
    }
    let segment = (ebml().len() + 5) as u64;
    let body = [
        el(SEEK_HEAD, &seek(INFO, LAST - segment)),
        el(TRACKS, &ac3()),
        cluster(0, &[plain(b"sound")]),
    ];
    let head = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
    let reached = Rc::new(Cell::new(false));
    let input = Endless {
        head,
        at: 0,
        reached: reached.clone(),
    };
    let demux = Demux::probe_seekable(input).unwrap();
    assert_eq!(demux.timestamp_scale_ns(), None);
    assert!(reached.get());
}

/// A file without a list of tracks is told from one that has it at its end.
#[test]
fn a_list_that_is_not_there_is_not_said_to_come_later() {
    let none = segment(&[info(1_000_000)]);
    assert_eq!(fault(&refused(&none)), Fault::NoTracks);
    let error = Demux::probe(&none[..]).unwrap_err();
    assert_eq!(fault(&error), Fault::NoTracks);
    let later = segment(&[cluster(0, &[]), el(TRACKS, &ac3())]);
    let error = Demux::probe(&later[..]).unwrap_err();
    assert!(matches!(error, Error::TracksAfterClusters));
}

/// A `Segment` of unknown size ends where the next file begins, and what a
/// `SeekHead` names behind that is none of its own, whole or cut: a file and a
/// pipe say the same of it.
#[test]
fn a_list_of_tracks_in_the_next_file_is_not_looked_for() {
    let len = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    let next = segment(&[el(TRACKS, &ac3()), cluster(0, &[plain(b"x")])]);
    let tracks = next.windows(4).position(|id| id == TRACKS.to_be_bytes());
    let at = len + tracks.unwrap() as u64;
    let own = [
        ebml(),
        el_unknown(SEGMENT, &el(SEEK_HEAD, &seek(TRACKS, at))),
    ]
    .concat();
    let joined = [own, next].concat();
    let cut = joined.len() - cluster(0, &[plain(b"x")]).len() - 1;
    for file in [&joined[..], &joined[..cut]] {
        let error = Demux::probe_seekable(Cursor::new(file)).unwrap_err();
        assert_eq!(fault(&error), Fault::NoTracks);
        let error = Demux::probe(file).unwrap_err();
        assert_eq!(fault(&error), Fault::NoTracks);
    }
}

/// Nor where a cluster of the file comes first, of whatever size: what is
/// behind the end of the `Segment` is not taken for its own, the list of tracks
/// and the scale of the timestamps alike. What is before that end is, also in
/// a `Segment` of unknown size.
#[test]
fn a_cluster_does_not_open_the_way_into_the_next_file() {
    let sound = [uint(TIMESTAMP, 0), plain(b"sound")].concat();
    let group = el(BLOCK_GROUP, &el(BLOCK, &block(1, 0, Lacing::None, &[b"s"])));
    let open = el_unknown(CLUSTER, &sound);
    let media = [
        el(CLUSTER, &sound),
        open.clone(),
        [&open[..], &group, &el(VOID, &[0; 9])].concat(),
        // more than is read ahead, in one cluster and in many
        el(
            CLUSTER,
            &[sound.clone(), el(VOID, &vec![0; 200_000])].concat(),
        ),
        [open, el(CUES, &vec![0; 70_000])].concat().repeat(3),
    ];
    let tracks = el(TRACKS, &ac3());
    let next = segment(&[info(7_000_000), tracks.clone(), cluster(0, &[plain(b"x")])]);
    let place = |id: u32| {
        let found = next.windows(4).position(|of| of == id.to_be_bytes());
        found.unwrap() as u64
    };
    let front = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    // alone, and with the next file behind it
    let files = |body: &[&[u8]]| {
        let own = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
        [own.clone(), [own, next.clone()].concat()].map(Cursor::new)
    };
    for (k, media) in media.iter().enumerate() {
        let behind = front + media.len() as u64;
        let seeks = el(SEEK_HEAD, &seek(TRACKS, behind + place(TRACKS)));
        for file in files(&[&seeks, media]) {
            let error = Demux::probe_seekable(file).unwrap_err();
            assert_eq!(fault(&error), Fault::NoTracks, "{k}");
        }
        let seeks = el(SEEK_HEAD, &seek(TRACKS, behind));
        for file in files(&[&seeks, media, &tracks]) {
            assert!(Demux::probe_seekable(file).is_ok(), "{k}");
        }
        // the scale, which a pipe does without
        let behind = behind + tracks.len() as u64;
        let seeks = el(SEEK_HEAD, &seek(INFO, behind + place(INFO)));
        for file in files(&[&seeks, &tracks, media]) {
            assert!(read(file.get_ref(), 1).clean, "{k}");
            let demux = Demux::probe_seekable(file).unwrap();
            assert_eq!(demux.timestamp_scale_ns(), None, "{k}");
        }
        let seeks = el(SEEK_HEAD, &seek(INFO, behind));
        for file in files(&[&seeks, &tracks, media, &info(3_000_000)]) {
            let demux = Demux::probe_seekable(file).unwrap();
            assert_eq!(demux.timestamp_scale_ns(), Some(3_000_000), "{k}");
        }
    }
}

/// Where damage hides how far a `Segment` of unknown size goes, nothing behind
/// it is known to be of the file.
#[test]
fn what_is_behind_damage_is_not_known_to_be_of_the_file() {
    let front = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    let sound = el_unknown(CLUSTER, &plain(b"sound"));
    for (broken, found) in [
        (vec![], true),
        // no id, an unknown size where there is none, and one past the end of
        // the file
        (vec![0; 300], false),
        (el_unknown(CUES, &[0; 300]), false),
        (el_sized(CUES, 1 << 40, &[0; 300])[..200].to_vec(), false),
    ] {
        let at = front + (sound.len() + broken.len()) as u64;
        let seeks = el(SEEK_HEAD, &seek(TRACKS, at));
        let body = [seeks, sound.clone(), broken, el(TRACKS, &ac3())];
        let file = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
        let demux = Demux::probe_seekable(Cursor::new(&file));
        assert_eq!(demux.is_ok(), found, "{at}");
    }
}

/// An element that says it is longer than the file does not open the way into
/// the next one, and neither does one that a `SeekHead` names itself.
#[test]
fn an_element_that_is_cut_hides_the_next_file() {
    let tracks = el(TRACKS, &ac3());
    let next = segment(&[info(7_000_000), tracks.clone(), cluster(0, &[plain(b"x")])]);
    let place = |id: u32| {
        let found = next.windows(4).position(|of| of == id.to_be_bytes());
        found.unwrap() as u64
    };
    let sound = cluster(0, &[plain(b"sound")]);
    let of = |body: &[&[u8]]| {
        let own = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
        [own, next.clone()].concat()
    };
    let front = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    let long = &el_sized(CUES, 1 << 40, &[0; 300])[..200];
    let behind = front + (sound.len() + long.len()) as u64;
    let file = of(&[
        &el(SEEK_HEAD, &seek(TRACKS, behind + place(TRACKS))),
        &sound,
        long,
    ]);
    let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
    assert_eq!(fault(&error), Fault::NoTracks);
    // the scale alone: a pipe goes without it, and a file says the same
    let behind = behind + tracks.len() as u64;
    let file = of(&[
        &el(SEEK_HEAD, &seek(INFO, behind + place(INFO))),
        &tracks,
        &sound,
        long,
    ]);
    let pipe = Demux::probe(&file[..]).unwrap();
    let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
    assert_eq!(demux.timestamp_scale_ns(), None);
    assert_eq!(pipe.timestamp_scale_ns(), None);
    // the cut one is visited first
    let cut = &el_sized(INFO, 1 << 40, &[0; 60])[..40];
    let two = |at: u64, next: u64| el(SEEK_HEAD, &[seek(INFO, at), seek(TRACKS, next)].concat());
    let front = two(0, 0).len() as u64 + sound.len() as u64;
    let file = of(&[
        &two(front, front + cut.len() as u64 + place(TRACKS)),
        &sound,
        cut,
    ]);
    let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
    assert_eq!(fault(&error), Fault::NoTracks);
}

/// What is inside another element is none of the `Segment` where its size is
/// not known: a file and a pipe find the same, and nothing of the next file is
/// taken for a part of this one.
#[test]
fn a_place_inside_an_element_is_no_place() {
    let front = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    let next = segment(&[el(TRACKS, &ac3()), cluster(0, &[plain(b"x")])]);
    let sound = cluster(0, &[plain(b"sound")]);
    let whole = el(TRACKS, &ac3());
    // all of it there, and the last of it in the next file
    for inside in [whole.clone(), el_sized(TRACKS, next.len() as u64, &[])] {
        let void = el(VOID, &inside);
        let at = (void.len() - inside.len()) as u64;
        let of = |at: u64, body: &[&[u8]]| {
            let seeks = el(SEEK_HEAD, &seek(TRACKS, front + at));
            let own = [
                ebml(),
                el_unknown(SEGMENT, &[&seeks, &body.concat()[..]].concat()),
            ];
            [own.concat(), next.clone()].concat()
        };
        let file = of(at, &[&void]);
        let pipe = Demux::probe(&file[..]).unwrap_err();
        let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
        assert_eq!(error.to_string(), pipe.to_string());
        assert_eq!(fault(&error), Fault::NoTracks);
        // a cluster ends what a pipe can look for
        let behind = at + sound.len() as u64;
        for file in [of(at, &[&void, &sound]), of(behind, &[&sound, &void])] {
            let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
            assert_eq!(fault(&error), Fault::NoTracks);
        }
    }
}

/// Nor is what comes behind the header of the next file, before its `Segment`.
#[test]
fn a_place_behind_the_next_header_is_no_place() {
    let sound = cluster(0, &[plain(b"sound")]);
    let front = el(SEEK_HEAD, &seek(TRACKS, 0)).len() as u64;
    for sound in [&sound[..], &[]] {
        let at = front + (sound.len() + ebml().len()) as u64;
        let body = [&el(SEEK_HEAD, &seek(TRACKS, at)), sound].concat();
        let own = [ebml(), el_unknown(SEGMENT, &body)].concat();
        let file = [own, ebml(), el(TRACKS, &ac3())].concat();
        let error = Demux::probe_seekable(Cursor::new(&file)).unwrap_err();
        assert_eq!(fault(&error), Fault::NoTracks);
    }
}

/// Places are visited as they come, also where a later one is before the last.
#[test]
fn a_place_before_the_last_one_is_found() {
    let two = |info: u64, tracks: u64| {
        let both = [seek(INFO, info), seek(TRACKS, tracks)].concat();
        el(SEEK_HEAD, &both)
    };
    let sound = el_unknown(CLUSTER, &[uint(TIMESTAMP, 0), plain(b"sound")].concat());
    let tracks = el(TRACKS, &ac3());
    let front = (two(0, 0).len() + sound.len()) as u64;
    let body = [
        two(front + tracks.len() as u64, front),
        sound,
        tracks,
        info(3_000_000),
    ];
    let file = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
    let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
    assert_eq!(demux.timestamp_scale_ns(), Some(3_000_000));
}

/// A loop is no matter where `Tracks` stands before the clusters, and an
/// index is passed over: it is not even looked into.
#[test]
fn seek_heads_and_cues_are_not_read_without_need() {
    let cues = el(CUES, &vec![0; 5 << 20]);
    let body = [
        el(SEEK_HEAD, &seek(SEEK_HEAD, 0)),
        cues.clone(),
        info(1_000_000),
        el(TRACKS, &ac3()),
        cues,
        cluster(0, &[plain(b"sound")]),
    ];
    let told = soon(|| read(&segment(&body), 1));
    assert!(told.clean && told.bytes == b"sound");
}

// 7. Void, CRC-32 and elements nobody knows.

#[test]
fn padding_is_passed_over_however_it_comes() {
    let small = el(VOID, &[]).repeat(100_000);
    let mix = [
        el(VOID, &vec![0xa3; 64 << 10]),
        el(0xbf, &[1, 2, 3, 4]),
        small.clone(),
    ]
    .concat();
    let body = [
        small.clone(),
        info(1_000_000),
        mix.clone(),
        el(
            TRACKS,
            &[el(0xbf, &[0; 4]), ac3(), el(VOID, &[0; 9])].concat(),
        ),
        mix.clone(),
        cluster(0, &[plain(SOUND[0]), mix, plain(SOUND[1])]),
    ];
    let whole = [ebml(), small, el(SEGMENT, &body.concat())].concat();
    let told = soon(|| read(&whole, 1));
    assert!(told.clean && told.errors.is_empty());
    assert_eq!(told.bytes, [SOUND[0], SOUND[1]].concat());
    assert_eq!(told.summary.unknown_elements, 0);
}

#[test]
fn an_element_nobody_knows_is_passed_over_and_counted() {
    let told = around(&el(0xb3, &block(1, 0, Lacing::None, &[b"lost"])));
    assert!(told.clean && told.errors.is_empty());
    assert_eq!(told.bytes, SOUND.concat());
    assert_eq!(told.summary.unknown_elements, 1);
}

// 8. Track numbers.

#[test]
fn a_list_that_does_not_tell_its_tracks_apart_is_refused() {
    let zero = track(0, AUDIO, "A_AC3", &[]);
    let none = el(0xae, &uint(0x83, 2));
    for (tracks, want) in [
        (zero, Fault::TrackNumber),
        (none, Fault::TrackNumber),
        ([ac3(), ac3()].concat(), Fault::TrackNumberTwice),
        (
            (1..=limits::TRACKS as u64 + 1)
                .flat_map(|n| track(n, 17, "S_VOBSUB", &[]))
                .collect(),
            Fault::TooManyTracks,
        ),
        (el(0xae, &el(0xd7, &[0; 9])), Fault::Value),
    ] {
        assert_eq!(refused_tracks(&el(TRACKS, &tracks)), want);
    }
    let most: Vec<Vec<u8>> = (1..=limits::TRACKS as u64)
        .map(|n| track(n, AUDIO, "A_AC3", &[]))
        .collect();
    let blocks = [simple(256, 0, Lacing::None, &[b"last"])];
    let told = read(&file(&most, &[cluster(0, &blocks)]), 256);
    assert_eq!(told.bytes, b"last");
    let body = [info(1_000_000), cluster(0, &[plain(b"x")])];
    let error = Demux::probe_seekable(Cursor::new(segment(&body))).unwrap_err();
    assert_eq!(fault(&error), Fault::NoTracks);
}

#[test]
fn a_track_that_is_not_audio_of_these_codecs_is_refused() {
    let tracks = [
        track(1, VIDEO, "V_AV1", &[]),
        track(2, AUDIO, "A_FLAC", &[]),
        el(0xae, &uint(0xd7, 3)),
    ];
    let file = file(&tracks, &[]);
    for (number, why) in [
        (1, Unsupported::NotAudio),
        (2, Unsupported::Codec),
        (3, Unsupported::NotAudio),
    ] {
        let error = open(&file, number).unwrap_err();
        assert!(
            matches!(error, Error::Unsupported { track, why: w } if track == number && w == why)
        );
    }
}

// 9. Timestamps.

#[test]
fn a_timestamp_scale_that_is_none_is_refused() {
    let body = [info(0), el(TRACKS, &ac3())];
    assert_eq!(fault(&refused(&segment(&body))), Fault::TimestampScale);
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let scale = el(0x23_314f, &bad.to_be_bytes());
        let tracks = [
            track(1, AUDIO, "A_AC3", &scale),
            track(2, AUDIO, "A_AC3", &[]),
        ];
        let file = file(&tracks, &[]);
        let error = open(&file, 1).unwrap_err();
        let why = Unsupported::TimestampScale;
        assert!(matches!(error, Error::Unsupported { why: w, .. } if w == why));
        assert!(open(&file, 2).is_ok());
    }
}

/// The formula of RFC 9559, section 11.2, at its edges. The sound is the
/// same whatever comes of it.
#[test]
fn timestamps_are_computed_without_running_over() {
    let at = |scale: u64, extra: &[u8], timestamp: u64, relative: i16| {
        let track = track(1, AUDIO, "A_AC3", extra);
        let blocks = [simple(1, relative, Lacing::None, &[b"sound"])];
        let body = [info(scale), el(TRACKS, &track), cluster(timestamp, &blocks)];
        let told = read(&segment(&body), 1);
        assert!(told.clean && told.bytes == b"sound");
        let kinds: Vec<_> = told.timing.anomalies.iter().map(|a| a.kind).collect();
        (told.timing.first_ns, kinds)
    };
    let delay = uint(0x56aa, 6_500_000);
    let speed = |x: f64| el(0x23_314f, &x.to_be_bytes());
    let sound = |ns| (Some(ns), vec![]);
    let beyond = (None, vec![AnomalyKind::OutOfRange]);
    let ms = 1_000_000;
    assert_eq!(at(ms, &[], 0, -32768), sound(-32_768_000_000));
    assert_eq!(at(ms, &[], 1000, 21), sound(1_021_000_000));
    assert_eq!(at(ms, &delay, 0, 0), sound(-6_500_000));
    assert_eq!(at(ms, &delay, 1000, 21), sound(1_014_500_000));
    let most = i128::from(u64::MAX);
    assert_eq!(
        at(ms, &[], u64::MAX, 32767),
        sound((most + 32767) * 1_000_000)
    );
    assert_eq!(at(u64::MAX, &[], u64::MAX, 32767), beyond);
    // the scale of the track is that of the block's own ticks alone
    assert_eq!(at(ms, &speed(0.5), 1000, 21), sound(1_010_500_000));
    assert_eq!(at(20_833, &speed(1.0 / 3.0), 0, 2), sound(13_889));
    assert_eq!(at(ms, &speed(1e300), 0, 1), beyond);
}

#[test]
fn timestamps_that_go_back_are_kept_and_the_sound_is_as_it_is() {
    let clusters = [
        cluster(100, &[plain(b"a"), simple(1, 40, Lacing::None, &[b"b"])]),
        cluster(50, &[plain(b"c"), plain(b"d")]),
        el(CLUSTER, &plain(b"e")),
        cluster(60, &[plain(b"f")]),
    ];
    let told = read(&file(&[ac3()], &clusters), 1);
    assert!(told.clean && told.errors.is_empty());
    assert_eq!(told.bytes, b"abcdef");
    let timing = &told.timing;
    let ms = |n: i128| Some(n * 1_000_000);
    assert_eq!((timing.first_ns, timing.last_ns), (ms(100), ms(60)));
    assert_eq!((timing.end_ns, timing.duration_ns()), (ms(140), ms(40)));
    assert_eq!(timing.anomaly_count, 2);
    let [back, missing] = &timing.anomalies[..] else {
        panic!("{:?}", timing.anomalies);
    };
    assert_eq!(back.kind, AnomalyKind::Backwards);
    assert_eq!((back.block, back.track_offset), (2, 2));
    assert_eq!((back.timestamp_ns, back.previous_ns), (ms(50), ms(140)));
    let whole = file(&[ac3()], &clusters);
    assert_eq!(whole[back.offset as usize..][..6], plain(b"c")[..6]);
    assert_eq!(missing.kind, AnomalyKind::Missing);
    assert_eq!((missing.block, missing.timestamp_ns), (4, None));
    assert_eq!(missing.previous_ns, ms(50));
}

#[test]
fn anomalies_are_counted_past_the_ones_that_are_kept() {
    let clusters: Vec<Vec<u8>> = (0..1000)
        .rev()
        .map(|t| cluster(t, &[plain(b"x")]))
        .collect();
    let told = read(&file(&[ac3()], &clusters), 1);
    assert_eq!(told.timing.anomaly_count, 999);
    assert_eq!(told.timing.anomalies.len(), limits::ANOMALIES);
    assert_eq!(told.timing.anomalies[255].block, 256);
}

/// The end of the last block: `BlockDuration`, on either side of the block
/// and above `DefaultDuration`, which counts for every frame of a lace.
#[test]
fn the_end_is_that_of_the_last_block() {
    let track = track(1, AUDIO, "A_AC3", &uint(0x23_e383, 32_000_000));
    let group = |parts: &[Vec<u8>]| el(BLOCK_GROUP, &parts.concat());
    let laced = simple(1, 10, Lacing::Fixed, &[b"a", b"b", b"c"]);
    let block = el(BLOCK, &block(1, 10, Lacing::None, &[b"a"]));
    let duration = uint(BLOCK_DURATION, 7);
    let other = el(BLOCK, &common::block(9, 10, Lacing::None, &[b"z"]));
    for (blocks, end) in [
        (vec![laced.clone()], 106),
        (vec![group(&[block.clone(), duration.clone()])], 17),
        (vec![group(&[duration.clone(), block.clone()])], 17),
        (vec![group(std::slice::from_ref(&block))], 42),
        // the duration of another track's block
        (vec![laced.clone(), group(&[other, duration.clone()])], 106),
        // a block that ends before the one before it
        (vec![laced, group(&[block, duration])], 106),
    ] {
        let told = read(
            &file(std::slice::from_ref(&track), &[cluster(0, &blocks)]),
            1,
        );
        assert_eq!(told.timing.end_ns, Some(end * 1_000_000));
    }
}

// 10. Inputs that end early.

/// A file cut at every byte of it. The bytes that come are the first of the
/// track, a frame that is not whole is not counted as one, and only a file
/// that states no size anywhere ends clean, where a cluster could end.
#[test]
fn a_file_cut_anywhere_is_never_called_whole() {
    let frames: [&[u8]; 4] = [b"first", b"second", b"third", b"fourth"];
    let sound = frames.concat();
    let group = el(
        BLOCK_GROUP,
        &el(BLOCK, &block(1, 0, Lacing::None, &frames[2..3])),
    );
    let bodies = [
        vec![uint(TIMESTAMP, 0), simple(1, 0, Lacing::Ebml, &frames[..2])],
        vec![uint(TIMESTAMP, 9), group, plain(frames[3])],
    ];
    let sizes = [5u64, 11, 16, 22];
    let head = [info(1_000_000), el(TRACKS, &ac3())].concat();
    let known: Vec<u8> = bodies
        .iter()
        .flat_map(|b| el(CLUSTER, &b.concat()))
        .collect();
    let open: Vec<u8> = bodies
        .iter()
        .flat_map(|b| el_unknown(CLUSTER, &b.concat()))
        .collect();
    let head_end = |segment: usize| (ebml().len() + segment + head.len()) as u64;
    for (file, first, states_ends) in [
        (segment(&[head.clone(), known.clone()]), head_end(5), true),
        (segment(&[head.clone(), open.clone()]), head_end(5), true),
        (
            [ebml(), el_unknown(SEGMENT, &[head.clone(), open].concat())].concat(),
            head_end(5),
            false,
        ),
    ] {
        let whole = read(&file, 1);
        assert!(whole.clean && whole.bytes == sound);
        let mut clean = 0;
        for len in 0..file.len() {
            let told = match harness::open(&file[..len], 1) {
                Ok(told) => told,
                Err(error) => {
                    assert!((len as u64) < first, "{len}: {error}");
                    let said = matches!(error, Error::Cut { offset } if offset == len as u64);
                    assert!(said || len < 4 && matches!(error, Error::NotMatroska));
                    continue;
                }
            };
            assert!(sound.starts_with(&told.bytes));
            let bytes = told.bytes.len() as u64;
            let whole = sizes.iter().filter(|&&end| end <= bytes).count();
            assert_eq!(told.summary.frames, whole as u64);
            if told.clean {
                clean += 1;
            } else {
                assert_eq!(told.cut_at(), len as u64);
                assert_eq!(told.errors.len(), 1, "{len}: {:?}", told.errors);
            }
        }
        // after the tracks, each Cluster header, each Timestamp and each
        // block or group but the last, which is the whole file
        assert_eq!(clean, if states_ends { 0 } else { 7 });
    }
}

/// The header that was stripped from a frame is not given for a frame the
/// input ends before.
#[test]
fn a_cut_between_stripped_frames_adds_nothing() {
    let track = track(1, AUDIO, "A_EAC3", &stripping(b"ab"));
    let blocks = [simple(1, 0, Lacing::Fixed, &[b"cdef", b"ghij"])];
    let whole = file(&[track], &[cluster(0, &blocks)]);
    for (less, bytes) in [
        (0, &b"abcdefabghij"[..]),
        (3, b"abcdefabg"),
        (4, b"abcdef"),
        (5, b"abcde"),
        (8, b""),
    ] {
        let told = read(&whole[..whole.len() - less], 1);
        assert_eq!(told.bytes, bytes, "{less}");
        assert_eq!(told.clean, less == 0);
    }
}

/// A file knows where it ends before a pipe does: what is seeked over is
/// held to its length all the same.
#[test]
fn a_cut_in_what_is_passed_over_is_found_in_a_file_too() {
    let big = vec![0; 300_000];
    let body = [
        info(1_000_000),
        el(TRACKS, &ac3()),
        cluster(0, &[plain(b"sound"), simple(9, 0, Lacing::None, &[&big])]),
    ];
    let whole = segment(&body);
    assert!(read(&whole, 1).clean);
    for less in [1, 1000, 250_000] {
        let told = read(&whole[..whole.len() - less], 1);
        assert_eq!(told.bytes, b"sound");
        assert_eq!(told.cut_at(), (whole.len() - less) as u64);
    }
}

// 11. Memory and time.

#[test]
fn metadata_have_one_limit_together() {
    let name = |len: usize| el(0x536e, &vec![b'n'; len]);
    let half = 4 << 20;
    let tracks = |len| el(TRACKS, &track(1, AUDIO, "A_AC3", &name(len)));
    let info = |len| {
        el(
            INFO,
            &[uint(TIMESTAMP_SCALE, 9), el(VOID, &vec![0; len])].concat(),
        )
    };
    let probe = |info: Vec<u8>, tracks: Vec<u8>| {
        let file = segment(&[info, tracks]);
        Demux::probe(&file[..]).map(|demux| demux.tracks().len())
    };
    assert_eq!(probe(info(half), tracks(half - 1000)).unwrap(), 1);
    let error = probe(info(half), tracks(half)).unwrap_err();
    assert_eq!(fault(&error), Fault::MetadataTooLarge);
}

/// A gigabyte that is only stated is not a gigabyte that is asked for.
#[test]
fn nothing_is_read_or_kept_by_a_length_the_file_states() {
    let giga = 1 << 30;
    let tracks = segment(&[el_sized(TRACKS, giga, &[])]);
    let error = soon(|| refused(&tracks));
    assert_eq!(fault(&error), Fault::PastParent);
    let seven = [
        ebml(),
        el_unknown(SEGMENT, &el_sized(TRACKS, 7 << 20, &[0; 99])),
    ]
    .concat();
    assert!(matches!(soon(|| refused(&seven)), Error::Cut { .. }));
    let block = el_sized(SIMPLE_BLOCK, giga, &[0x81, 0, 0, 0, 1, 2, 3]);
    let open = el_unknown(CLUSTER, &block);
    let body = [info(1_000_000), el(TRACKS, &ac3()), open].concat();
    let file = [ebml(), el_unknown(SEGMENT, &body)].concat();
    let told = soon(|| read(&file, 1));
    assert_eq!(told.bytes, b"");
    assert_eq!(fault(&told.errors[0]), Fault::BlockTooLarge);
}

/// The largest block is read and one byte more is not; of another track it
/// may be of any size.
#[test]
fn a_block_has_a_limit_on_the_track_that_is_read() {
    let most = limits::BLOCK as usize;
    let data = vec![3; most - 3];
    let blocks = [
        simple(1, 0, Lacing::None, &[&data[1..]]),
        simple(1, 0, Lacing::None, &[&data]),
        simple(9, 0, Lacing::None, &[&vec![0; most + 9]]),
        plain(b"end"),
    ];
    let file = file(&[ac3()], &[cluster(0, &blocks)]);
    let demux = Demux::probe(Pieces {
        bytes: &file,
        most: 1 << 16,
    })
    .unwrap();
    let key = demux.tracks()[0].key();
    let told = harness::drain(&mut demux.select(key).unwrap(), 1 << 20);
    assert_eq!(told.faults(), [Fault::BlockTooLarge]);
    assert_eq!(told.bytes.len(), most - 4 + 3);
    assert_eq!(told.summary.frames, 2);
}
