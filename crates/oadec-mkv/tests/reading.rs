//! Sound files: the bytes that come out are the bytes that went in.

mod common;
mod harness;

use std::io::{Cursor, Read};

use common::*;
use harness::{Pieces, read, refused};
use oadec_mkv::{Codec, Demux, Error, Fault, TrackKey, TrackKind, TrackReader, Unsupported};

const MLP: &[u8] = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.mlp");
const EC3: &[u8] = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.ec3");

/// `frames` in blocks of `laced` frames, `per` blocks to a cluster, a frame
/// of video before each block.
fn clusters(number: u64, frames: &[&[u8]], lacing: Lacing, laced: usize) -> Vec<Vec<u8>> {
    let video = simple(1, 0, Lacing::None, &[&[0x55; 300]]);
    let blocks: Vec<Vec<u8>> = frames
        .chunks(laced)
        .flat_map(|frames| {
            let lacing = if frames.len() == 1 {
                Lacing::None
            } else {
                lacing
            };
            [video.clone(), simple(number, 0, lacing, frames)]
        })
        .collect();
    blocks
        .chunks(16)
        .enumerate()
        .map(|(i, blocks)| cluster(i as u64 * 100, blocks))
        .collect()
}

fn with_video(number: u64, codec: &str, extra: &[u8]) -> Vec<Vec<u8>> {
    vec![
        track(1, VIDEO, "V_MPEGH/ISO/HEVC", &[]),
        track(number, AUDIO, codec, extra),
    ]
}

#[test]
fn a_track_is_the_stream_that_was_put_in() {
    for (stream, codec, mlp) in [(MLP, "A_TRUEHD", true), (EC3, "A_EAC3", false)] {
        let frames = frames(stream, mlp);
        let file = file(
            &with_video(2, codec, &[]),
            &clusters(2, &frames, Lacing::None, 1),
        );
        let told = read(&file, 2);
        assert!(told.bytes == stream, "{codec}");
        assert!(told.clean && told.errors.is_empty());
        assert_eq!(told.summary.frames, frames.len() as u64);
        assert_eq!(told.summary.blocks, frames.len() as u64);
        assert_eq!(told.summary.stray_blocks, 0);
        assert_eq!(told.summary.unknown_elements, 0);
        assert_eq!(told.summary.data_after_segment, None);
    }
}

#[test]
fn every_lacing_gives_every_frame_in_order() {
    for (stream, codec, mlp) in [(MLP, "A_TRUEHD", true), (EC3, "A_EAC3", false)] {
        let frames = frames(stream, mlp);
        for lacing in [Lacing::Xiph, Lacing::Ebml, Lacing::Fixed] {
            // the access units of the TrueHD stream are of many sizes, which
            // fixed lacing has no way to write
            if lacing == Lacing::Fixed && mlp {
                continue;
            }
            for laced in [2, 8, 256] {
                let file = file(
                    &with_video(2, codec, &[]),
                    &clusters(2, &frames, lacing, laced),
                );
                let told = read(&file, 2);
                assert!(told.bytes == stream, "{codec} {lacing:?} {laced}");
                assert!(told.clean && told.errors.is_empty());
                assert_eq!(told.summary.frames, frames.len() as u64);
            }
        }
    }
}

/// The worked examples of RFC 9559, sections 10.3.2 to 10.3.4, byte for byte.
#[test]
fn the_laces_of_the_standard_are_read_as_it_reads_them() {
    let frames = [vec![1u8; 800], vec![2; 500], vec![3; 1000]];
    let all = frames.concat();
    let even = vec![4u8; 2400];
    for (head, data) in [
        (&[0x02, 0x02, 0xff, 0xff, 0xff, 0x23, 0xff, 0xf5][..], &all),
        (&[0x06, 0x02, 0x43, 0x20, 0x5e, 0xd3], &all),
        (&[0x04, 0x02], &even),
    ] {
        let block = [&[0x81, 0, 0], head, data].concat();
        let file = file(
            &[track(1, AUDIO, "A_AC3", &[])],
            &[cluster(0, &[el(SIMPLE_BLOCK, &block)])],
        );
        let told = read(&file, 1);
        assert!(told.clean && &told.bytes == data, "{head:x?}");
        assert_eq!(told.summary.frames, 3);
    }
}

/// A frame of 255 bytes, or of a multiple of it, is followed by a zero in a
/// Xiph lace, and a difference may be the largest its bytes hold.
#[test]
fn laces_at_the_edges_of_their_codes() {
    let sizes = [255usize, 510, 254, 1, 0, 64, 128, 65, 8320, 8193, 1, 9];
    let owned: Vec<Vec<u8>> = sizes.iter().map(|&n| vec![n as u8; n]).collect();
    let frames: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
    for lacing in [Lacing::Xiph, Lacing::Ebml] {
        let file = file(
            &[track(1, AUDIO, "A_AC3", &[])],
            &[cluster(0, &[simple(1, 0, lacing, &frames)])],
        );
        let told = read(&file, 1);
        assert!(told.clean && told.bytes == owned.concat(), "{lacing:?}");
        assert_eq!(told.summary.frames, sizes.len() as u64);
    }
}

#[test]
fn a_stripped_header_goes_back_before_every_frame() {
    let whole = frames(EC3, false);
    let bare: Vec<&[u8]> = whole.iter().map(|frame| &frame[2..]).collect();
    let track = with_video(2, "A_EAC3", &stripping(&[0x0b, 0x77]));
    for (lacing, laced) in [(Lacing::None, 1), (Lacing::Xiph, 3), (Lacing::Ebml, 5)] {
        let told = read(&file(&track, &clusters(2, &bare, lacing, laced)), 2);
        assert!(told.clean && told.bytes == EC3, "{lacing:?}");
        assert_eq!(told.summary.frames, whole.len() as u64);
    }
}

fn encoding(scope: u64, algo: u64, settings: &[u8]) -> Vec<u8> {
    let compression = el(0x5034, &[uint(0x4254, algo), el(0x4255, settings)].concat());
    el(ENCODING, &[uint(0x5032, scope), compression].concat())
}

/// What was done to `CodecPrivate` alone is not done to the frames, and is
/// no matter to them.
#[test]
fn an_encoding_of_the_codec_data_alone_is_passed_over() {
    let private = [encoding(2, 0, &[]), encoding(2, 3, b"no")].concat();
    for scope in [1, 3] {
        let frames = encoding(scope, 3, b"ab");
        for layers in [[&private[..], &frames], [&frames, &private]] {
            let track = track(1, AUDIO, "A_AC3", &el(ENCODINGS, &layers.concat()));
            let blocks = [simple(1, 0, Lacing::Xiph, &[b"cd", b"e"])];
            let told = read(&file(&[track], &[cluster(0, &blocks)]), 1);
            assert_eq!(told.bytes, b"abcdabe");
        }
    }
}

#[test]
fn segment_and_clusters_may_be_of_unknown_size() {
    for (stream, codec, mlp) in [(MLP, "A_TRUEHD", true), (EC3, "A_EAC3", false)] {
        let frames = frames(stream, mlp);
        let half = frames.len() / 2;
        let part = |frames: &[&[u8]], at: u64| {
            let blocks: Vec<u8> = frames
                .iter()
                .flat_map(|frame| simple(2, 0, Lacing::None, &[frame]))
                .collect();
            // an element of no known id does not end the cluster
            let stranger = el(0x4abc, b"?");
            el_unknown(CLUSTER, &[uint(TIMESTAMP, at), stranger, blocks].concat())
        };
        let body = [
            info(1_000_000),
            el(TRACKS, &with_video(2, codec, &[]).concat()),
            part(&frames[..half], 0),
            // a sibling does
            el(CUES, &[0xbb, 0x80]),
            part(&frames[half..], 1000),
        ]
        .concat();
        let known = [ebml(), el(SEGMENT, &body)].concat();
        let unknown = [ebml(), el_unknown(SEGMENT, &body)].concat();
        for file in [known, unknown] {
            let told = read(&file, 2);
            assert!(told.clean && told.bytes == stream, "{codec}");
            assert_eq!(told.summary.unknown_elements, 2);
            assert_eq!(told.timing.last_ns, Some(1_000_000_000));
        }
    }
}

#[test]
fn a_block_group_is_read_like_a_simple_block() {
    let blocks: Vec<Vec<u8>> = (0..4)
        .map(|i| {
            let group = [
                el(BLOCK, &block(1, i * 10, Lacing::None, &[&[i as u8; 9]])),
                el(0x75a1, &[0; 40]),
                uint(BLOCK_DURATION, 32),
                el(0xfb, &[0xf6]),
            ];
            el(BLOCK_GROUP, &group.concat())
        })
        .collect();
    let file = file(
        &[track(1, AUDIO, "A_AC3", &[])],
        &[cluster(5, &blocks), cluster(50, &blocks[..1])],
    );
    let told = read(&file, 1);
    assert!(told.clean);
    let want: Vec<u8> = [0u8, 1, 2, 3, 0].iter().flat_map(|&i| [i; 9]).collect();
    assert_eq!(told.bytes, want);
    assert_eq!(told.summary.unknown_elements, 0);
    assert_eq!(told.timing.end_ns, Some(82_000_000));
}

/// Track numbers of every length a block writes them in, and the blocks of
/// other tracks and of a track nobody declared in between.
#[test]
fn a_track_is_found_by_its_number_whatever_its_length() {
    let whole = frames(EC3, false);
    for number in [126u64, 127, 200, 20_000, 3_000_000, (1 << 56) - 2] {
        let mut blocks = Vec::new();
        for frame in whole.iter().take(12) {
            blocks.push(simple(number, 0, Lacing::None, &[frame]));
            blocks.push(simple(99, 0, Lacing::None, &[b"nobody's"]));
            blocks.push(simple(7, 0, Lacing::None, &[b"another"]));
        }
        let tracks = [
            track(7, AUDIO, "A_AC3", &[]),
            track(number, AUDIO, "A_EAC3", &[]),
        ];
        let told = read(&file(&tracks, &[cluster(0, &blocks)]), number);
        assert!(told.clean && told.bytes == whole[..12].concat(), "{number}");
        assert_eq!(told.summary.stray_blocks, 12);
    }
}

#[test]
fn the_list_says_what_every_track_is() {
    let extra = [
        el(0x22_b59c, b"fre"),
        el(0x22_b59d, b"fr-CA"),
        el(0x536e, "Türkçe".as_bytes()),
        uint(0x88, 0),
        uint(0xb9, 0),
        uint(0x56aa, 6_500_000),
        uint(0x23_e383, 32_000_000),
    ]
    .concat();
    let zlib = el(ENCODINGS, &encoding(1, 0, &[]));
    let file = file(
        &[
            track(1, VIDEO, "V_MPEG4/ISO/AVC", &zlib),
            track(2, AUDIO, "A_EAC3", &extra),
            track(3, AUDIO, "A_DTS", &el(0x22_b59c, b"ger")),
            track(4, 17, "S_TEXT/UTF8", &[]),
            // a UID of 0 is none, and an empty Language is the default
            el(
                0xae,
                &[
                    uint(0xd7, 5),
                    uint(0x73c5, 0),
                    uint(0x83, AUDIO),
                    el(0x86, b"A_TRUEHD"),
                    el(0x22_b59c, b""),
                ]
                .concat(),
            ),
            track(6, 33, "A_AC3", &[]),
        ],
        &[],
    );
    let demux = Demux::probe(&file[..]).unwrap();
    let tracks = demux.tracks();
    let kinds: Vec<_> = tracks
        .iter()
        .map(|t| (t.number, t.kind, t.codec, t.unsupported))
        .collect();
    use TrackKind::{Audio, Other, Subtitle, Video};
    use Unsupported::{Codec as OtherCodec, NotAudio};
    assert_eq!(
        kinds,
        [
            (1, Video, None, Some(NotAudio)),
            (2, Audio, Some(Codec::Eac3), None),
            (3, Audio, None, Some(OtherCodec)),
            (4, Subtitle, None, Some(NotAudio)),
            (5, Audio, Some(Codec::TrueHd), None),
            (6, Other(33), Some(Codec::Ac3), Some(NotAudio)),
        ]
    );
    let second = &tracks[1];
    assert_eq!(second.uid, Some(1002));
    assert_eq!(second.language, "fr-CA");
    assert_eq!(second.name.as_deref(), Some("Türkçe"));
    assert!(!second.default && !second.enabled);
    assert_eq!(second.codec_delay_ns, 6_500_000);
    assert_eq!(second.default_duration_ns, Some(32_000_000));
    assert_eq!(second.codec_id, "A_EAC3");
    // the defaults of the standard
    assert_eq!(tracks[2].language, "ger");
    assert_eq!(tracks[4].language, "eng");
    assert_eq!(tracks[5].language, "eng");
    assert!(tracks[4].default && tracks[4].enabled);
    assert_eq!(tracks[4].name, None);
    assert_eq!(tracks[4].uid, None);
    assert_eq!(tracks[4].default_duration_ns, None);
}

/// A file opened again is asked for the track of the first time: one with
/// its number and another UID is another track.
#[test]
fn a_track_is_selected_by_number_and_uid() {
    let file = file(&[track(3, AUDIO, "A_AC3", &[])], &[]);
    let probe = || Demux::probe(&file[..]).unwrap();
    let key = |uid| TrackKey { number: 3, uid };
    assert_eq!(probe().tracks()[0].key(), key(Some(1003)));
    assert!(probe().select(key(Some(1003))).is_ok());
    for other in [
        key(Some(1)),
        key(None),
        TrackKey {
            number: 1,
            uid: Some(1003),
        },
    ] {
        let error = probe().select(other).unwrap_err();
        assert!(matches!(error, Error::NoSuchTrack(k) if k == other));
    }
    let error = probe().select(key(Some(1))).unwrap_err();
    assert_eq!(error.to_string(), "there is no track 3 (UID 1)");
}

fn seek_head(entries: &[(u32, u64)]) -> Vec<u8> {
    let seeks: Vec<u8> = entries
        .iter()
        .flat_map(|&(id, at)| {
            // positions of eight bytes, so that writing one moves nothing
            let position = el(0x53ac, &at.to_be_bytes());
            el(0x4dbb, &[el(0x53ab, &id.to_be_bytes()), position].concat())
        })
        .collect();
    el(SEEK_HEAD, &seeks)
}

/// `Tracks` at the end of the file, where a writer in one pass puts it: a
/// file is read, straight or by way of a second `SeekHead`, and a pipe says
/// why it is not.
#[test]
fn tracks_after_the_clusters_are_found_in_a_file() {
    let clusters = [
        cluster(0, &[simple(1, 0, Lacing::None, &[&[7; 70_000]])]),
        cluster(40, &[simple(1, 0, Lacing::None, &[b"end"])]),
    ]
    .concat();
    let tracks = el(TRACKS, &track(1, AUDIO, "A_TRUEHD", &[]));
    let one = seek_head(&[(TRACKS, 0)]).len() as u64;
    let two = seek_head(&[(TRACKS, 0), (INFO, 0)]).len() as u64;
    let info = info(500_000);
    let start = clusters.len() as u64;
    let direct = [
        seek_head(&[
            (TRACKS, two + start + info.len() as u64),
            (INFO, two + start),
        ]),
        clusters.clone(),
        info.clone(),
        tracks.clone(),
    ];
    let by_way = [
        seek_head(&[(SEEK_HEAD, one + start)]),
        clusters.clone(),
        seek_head(&[
            (TRACKS, one + start + two + info.len() as u64),
            (INFO, one + start + two),
        ]),
        info,
        tracks,
    ];
    for body in [direct.concat(), by_way.concat()] {
        let file = [ebml(), el(SEGMENT, &body)].concat();
        let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
        let key = demux.tracks()[0].key();
        let mut reader = demux.select(key).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, [&[7; 70_000][..], b"end"].concat());
        assert_eq!(reader.timing().last_ns, Some(20_000_000));
        let error = Demux::probe(&file[..]).unwrap_err();
        assert!(matches!(error, Error::TracksAfterClusters), "{error}");
    }
}

/// `Info` behind the clusters is worth a visit too, and a file goes on
/// without one: a tick is a millisecond then.
#[test]
fn the_timestamp_scale_is_looked_for_and_done_without() {
    let clusters = cluster(40, &[simple(1, 0, Lacing::None, &[b"end"])]);
    let tracks = el(TRACKS, &track(1, AUDIO, "A_TRUEHD", &[]));
    let at = seek_head(&[(INFO, 0)]).len() + tracks.len() + clusters.len();
    let last = |first: Vec<u8>, info: Vec<u8>| {
        let body = [first, tracks.clone(), clusters.clone(), info].concat();
        let file = [ebml(), el(SEGMENT, &body)].concat();
        let demux = Demux::probe_seekable(Cursor::new(&file)).unwrap();
        let key = demux.tracks()[0].key();
        let mut reader = demux.select(key).unwrap();
        assert_eq!(reader.read(&mut [0; 9]).unwrap(), 3);
        reader.timing().last_ns
    };
    let second = |ns: i128| Some(40 * ns);
    let found = seek_head(&[(INFO, at as u64)]);
    assert_eq!(last(found, info(2_000)), second(2_000));
    assert_eq!(last(vec![], info(2_000)), second(1_000_000));
    // a promise that is not kept
    let wrong = seek_head(&[(INFO, 3)]);
    assert_eq!(last(wrong, info(2_000)), second(1_000_000));
}

/// An input is read from where it stands, and offsets count from there.
#[test]
fn an_input_that_seeks_is_read_from_where_it_stands() {
    let body = file(
        &with_video(2, "A_AC3", &[]),
        &[cluster(
            0,
            &[
                simple(1, 0, Lacing::None, &[&vec![0; 200_000]]),
                simple(2, 0, Lacing::None, &[b"sound"]),
                simple(1, 0, Lacing::None, &[&vec![0; 200_000]]),
                simple(2, 0, Lacing::None, &[b"track"]),
            ],
        )],
    );
    let mut whole = Cursor::new([&[9u8; 1000][..], &body].concat());
    whole.set_position(1000);
    let demux = Demux::probe_seekable(whole).unwrap();
    let key = demux.tracks()[1].key();
    let mut bytes = Vec::new();
    demux.select(key).unwrap().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"soundtrack");
}

/// Every block is told of as it begins, before its bytes: where it is, when,
/// and how many frames it laces, one without a byte as well.
#[test]
fn a_block_is_told_of_as_it_begins() {
    let blocks = [
        simple(1, 9, Lacing::None, &[b"picture"]),
        simple(2, 3, Lacing::Xiph, &[b"one", b"and two"]),
        simple(2, 5, Lacing::None, &[b""]),
        simple(2, -4, Lacing::None, &[b"three"]),
        simple(2, 8, Lacing::None, &[b""]),
    ];
    // a tick of the track is two and a half of the file, or less than one, and
    // no less than what it is
    for (scale, tick_ns, third) in [
        (2.5f64, 2_500_000, 30_000_000),
        (0.5, 500_000, 38_000_000),
        (0.000_000_25, 1, 39_999_999),
    ] {
        let of_track = el(0x23_314f, &scale.to_be_bytes());
        let file = file(
            &with_video(2, "A_TRUEHD", &of_track),
            &[cluster(40, &blocks)],
        );
        let demux = Demux::probe(&file[..]).unwrap();
        let key = demux.tracks()[1].key();
        let mut reader = demux.select(key).unwrap();
        let (mut stamps, mut bytes) = (Vec::new(), Vec::new());
        loop {
            let mut few = [0; 4];
            let n = reader.read_stamped(&mut few, |of| stamps.push(of)).unwrap();
            if n == 0 {
                break;
            }
            // none is told of behind what was read: at its end is one without
            // a byte
            assert!(stamps.last().unwrap().track_offset <= (bytes.len() + n) as u64);
            bytes.extend_from_slice(&few[..n]);
        }
        assert_eq!(bytes, b"oneand twothree");
        let told: Vec<_> = stamps
            .iter()
            .map(|of| (of.track_offset, of.frames))
            .collect();
        assert_eq!(told, [(0, 2), (10, 1), (10, 1), (15, 1)]);
        assert!(stamps.iter().all(|of| of.tick_ns == tick_ns));
        assert_eq!(stamps[2].timestamp_ns, Some(third));
        for (of, block) in stamps.iter().zip(&blocks[1..]) {
            assert!(file[of.offset as usize..].starts_with(block));
        }
    }
}

/// How far the input is read, for whoever shows it: past what was given
/// out, never back, and to the end, by seek and by pipe alike.
#[test]
fn the_place_in_the_input_is_told_along_the_way() {
    fn places<R: Read>(demux: Demux<R>) -> Vec<u64> {
        let key = demux.tracks()[1].key();
        let mut reader = demux.select(key).unwrap();
        let mut places = vec![reader.input_offset()];
        while reader.read(&mut [0; 5]).unwrap() > 0 {
            places.push(reader.input_offset());
        }
        places.push(reader.input_offset());
        places
    }
    let video = simple(1, 0, Lacing::None, &[&vec![0; 200_000]]);
    let sound = simple(2, 0, Lacing::None, &[b"sound"]);
    let track = simple(2, 0, Lacing::None, &[b"track"]);
    let blocks = [video.clone(), sound, video.clone(), track, video.clone()];
    let cluster = cluster(0, &blocks);
    let file = file(&with_video(2, "A_AC3", &[]), std::slice::from_ref(&cluster));
    let end = file.len();
    let second = end - video.len();
    let first = second - blocks[3].len() - video.len();
    let want = [end - cluster.len(), first, second, end].map(|at| at as u64);
    let bytes = &file[..];
    assert_eq!(
        places(Demux::probe(Pieces { bytes, most: 999 }).unwrap()),
        want
    );
    assert_eq!(
        places(Demux::probe_seekable(Cursor::new(bytes)).unwrap()),
        want
    );
}

/// A decode may run on another thread than the one that opened the file.
#[test]
fn a_reader_can_be_handed_to_a_thread() {
    fn assert_send<T: Send>() {}
    assert_send::<Demux<std::fs::File>>();
    assert_send::<TrackReader<std::fs::File>>();
    assert_send::<Error>();
}

/// What follows the end of the `Segment` is reported and not read; padding
/// is nothing to report.
#[test]
fn a_second_file_joined_to_the_first_is_noticed() {
    let one = file(
        &[track(1, AUDIO, "A_AC3", &[])],
        &[cluster(0, &[simple(1, 0, Lacing::None, &[b"one"])])],
    );
    let end = one.len() as u64;
    let after = |more: &[u8]| {
        let told = read(&[&one, more].concat(), 1);
        assert!(told.clean && told.errors.is_empty());
        assert_eq!(told.bytes, b"one");
        told.summary.data_after_segment
    };
    assert_eq!(after(&el(VOID, &[0; 90])), None);
    assert_eq!(after(&one), Some(end));
    assert_eq!(after(&[el(VOID, &[]), one.clone()].concat()), Some(end + 2));
    assert_eq!(after(&[0; 50]), Some(end));
    assert_eq!(after(&el_sized(VOID, 1 << 40, &[])), Some(end));
    // a Segment of unknown size is ended by the next file
    let body = el(TRACKS, &track(1, AUDIO, "A_AC3", &[]));
    let cluster = cluster(0, &[simple(1, 0, Lacing::None, &[b"one"])]);
    let open = [ebml(), el_unknown(SEGMENT, &[body, cluster].concat())].concat();
    let told = read(&[open.clone(), one].concat(), 1);
    assert!(told.clean && told.bytes == b"one");
    assert_eq!(told.summary.data_after_segment, Some(open.len() as u64));
}

#[test]
fn what_is_not_matroska_is_said_to_be_something_else() {
    for bytes in [&b""[..], &[0x1a, 0x45, 0xdf], b"RIFF....WAVE", EC3, MLP] {
        assert!(matches!(refused(bytes), Error::NotMatroska));
    }
    let head = |children: &[Vec<u8>]| {
        let body = el(TRACKS, &track(1, AUDIO, "A_AC3", &[]));
        let header = el(0x1a45_dfa3, &children.concat());
        let file = [header, el(SEGMENT, &body)].concat();
        Demux::probe(&file[..]).map(|_| ())
    };
    let matroska = el(0x4282, b"matroska");
    for sound in [
        vec![matroska.clone()],
        vec![el(0x4282, b"webm\0\0"), uint(0x4285, 4)],
        vec![matroska.clone(), uint(0x42f3, 1), uint(0x42f2, 4)],
    ] {
        head(&sound).unwrap();
    }
    for other in [
        vec![],
        vec![el(0x4282, b"mkv")],
        vec![matroska.clone(), uint(0x42f7, 2)],
        vec![matroska.clone(), uint(0x4285, 5)],
        vec![matroska.clone(), uint(0x42f2, 5)],
        vec![matroska.clone(), uint(0x42f3, 9)],
        vec![matroska, uint(0x42f3, 0)],
    ] {
        let error = head(&other).unwrap_err();
        assert_eq!(harness::fault(&error), Fault::Header, "{other:x?}");
    }
}

/// A failing input is neither a cut nor a damaged file, and what was read
/// before it failed is given out first; a read that was only interrupted is
/// done again.
#[test]
fn a_read_that_fails_is_told_from_an_input_that_ends() {
    struct Fails<'a>(Pieces<'a>, bool);
    impl Read for Fails<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            match self.0.read(out)? {
                0 => Err(std::io::Error::other("the disk is gone")),
                n => Ok(n),
            }
        }
    }
    let file = file(
        &[track(1, AUDIO, "A_AC3", &[])],
        &[cluster(0, &[simple(1, 0, Lacing::None, &[&[5; 100]])])],
    );
    let bytes = &file[..file.len() - 40];
    for size in [16, 1 << 17] {
        let demux = Demux::probe(Fails(Pieces { bytes, most: 50 }, false)).unwrap();
        let key = demux.tracks()[0].key();
        let mut reader = demux.select(key).unwrap();
        let told = harness::drain(&mut reader, size);
        assert_eq!(told.bytes, [5; 60]);
        assert_eq!(told.summary.frames, 0);
        let [Error::Io { offset, .. }] = &told.errors[..] else {
            panic!("{:?}", told.errors);
        };
        assert_eq!(*offset, bytes.len() as u64);
        let error = std::io::Error::from(told.errors[0].clone());
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(error.to_string().ends_with("the disk is gone"));
    }
}
