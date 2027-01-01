//! A track of a Matroska file through the source layer: the bytes of the
//! stream, however it lies in the file and however it is read; the same track
//! every time the file is opened; and what a walk over it is told.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use oadec_engine::source::{MkvTrack, Source, Walk, Watcher, arriving, opened};

#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
use mkv::{AUDIO, CUES, Lacing, SIMPLE_BLOCK, VIDEO, el, simple, uint};

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
    std::fs::read(dir.join(name)).unwrap()
}

/// A file that is removed when the test is done with it.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("oadec-mkv-{tag}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A file of the frames as track 2, `laced` of them to a block, and `blocks`
/// blocks to a cluster, with a picture of `picture` bytes before each.
fn film(frames: &[&[u8]], laced: usize, lacing: Lacing, blocks: usize, picture: usize) -> Vec<u8> {
    let picture = vec![0x5a; picture];
    let blocks_of: Vec<Vec<u8>> = frames
        .chunks(laced)
        .map(|frames| {
            // a lace of one size needs frames of one size
            let same = frames.iter().all(|frame| frame.len() == frames[0].len());
            let lacing = match lacing {
                _ if frames.len() == 1 => Lacing::None,
                Lacing::Fixed if !same => Lacing::Xiph,
                lacing => lacing,
            };
            let picture = simple(1, 0, Lacing::None, &[&picture]);
            [picture, simple(2, 0, lacing, frames)].concat()
        })
        .collect();
    let mut parts: Vec<Vec<u8>> = blocks_of
        .chunks(blocks)
        .map(|blocks| mkv::cluster(0, blocks))
        .collect();
    parts.push(el(CUES, &[7; 99]));
    mkv::file(
        &[
            mkv::track(1, VIDEO, "V_AV1", &[]),
            mkv::track(2, AUDIO, "A_TRUEHD", &[]),
        ],
        &parts,
    )
}

/// Reads to the end into buffers of `len` bytes, of which only the last may
/// be left short: readers that fill a buffer rely on it.
fn read_by(mut reader: impl Read, len: usize) -> Vec<u8> {
    let (mut out, mut buf, mut ended) = (Vec::new(), vec![0; len], false);
    loop {
        let n = reader.read(&mut buf).unwrap();
        assert!(!ended || n == 0, "a short read was not the end");
        if n == 0 {
            return out;
        }
        ended = n < len;
        out.extend_from_slice(&buf[..n]);
    }
}

/// A pipe that gives a few bytes at a time.
struct Dribble(io::Cursor<Vec<u8>>, usize);

impl Read for Dribble {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn a_track_is_the_stream_however_it_lies_in_the_file() {
    for name in [
        "truehd-51-88k.thd",
        "authored-scene.ec3",
        "authored-scene.mlp",
    ] {
        let stream = fixture(name);
        let frames = mkv::frames(&stream, !name.ends_with("ec3"));
        for (laced, lacing) in [
            (1, Lacing::None),
            (2, Lacing::Xiph),
            (5, Lacing::Fixed),
            (7, Lacing::Ebml),
        ] {
            for (blocks, picture) in [(1, 0), (6, 700), (1000, 70_000)] {
                let bytes = film(&frames, laced, lacing, blocks, picture);
                let file = Temp::new("lies", &bytes);
                let source = Source::named(&file.0, None).unwrap();
                assert!(source.track().is_some());
                assert!(source.name().ends_with(" (track 2)"));
                for len in [1, 977, 65_536, 4 << 20] {
                    let read = read_by(source.open().unwrap(), len);
                    assert!(read == stream, "{name}, {lacing:?}, {blocks}, {len}");
                }
                let pipe = Dribble(io::Cursor::new(bytes), 1013);
                let (reader, track) = arriving(Box::new(pipe), "a pipe", None).unwrap();
                assert!(track.is_some());
                assert!(read_by(reader, 65_536) == stream, "{name} from a pipe");
            }
        }
    }
}

/// What is no Matroska file goes through as it is, from its first byte.
#[test]
fn another_stream_is_left_alone() {
    let stream = fixture("truehd-51-88k.thd");
    let file = Temp::new("raw", &stream);
    let source = Source::named(&file.0, None).unwrap();
    assert!(source.track().is_none());
    assert_eq!(source.name(), file.0.display().to_string());
    assert_eq!(source.size().unwrap(), stream.len() as u64);
    for bytes in [&stream[..], &stream[..5], &[]] {
        for most in [1, 3, 1 << 20] {
            let pipe = Dribble(io::Cursor::new(bytes.to_vec()), most);
            let (mut reader, track) = arriving(Box::new(pipe), "a pipe", None).unwrap();
            assert!(track.is_none());
            // into less than what was looked at to tell it, and then the rest
            let (mut out, mut few) = (Vec::new(), [0; 3]);
            let n = reader.read(&mut few).unwrap();
            out.extend_from_slice(&few[..n]);
            reader.read_to_end(&mut out).unwrap();
            assert!(out == bytes);
        }
        std::fs::write(&file.0, bytes).unwrap();
        let open = std::fs::File::open(&file.0).unwrap();
        let (reader, track) = opened(open, "a file", None).unwrap();
        assert!(track.is_none());
        assert!(read_by(reader, 1000) == bytes);
    }
}

/// A pipe that fails within the bytes that tell what it is gives them, and
/// then its error.
#[test]
fn an_error_in_the_first_bytes_is_said_where_it_was_met() {
    struct Fails(usize);
    impl Read for Fails {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(io::Error::other("the pipe broke"));
            }
            self.0 -= 1;
            buf[0] = 0xf8;
            Ok(1)
        }
    }
    for given in [0, 3, 8, 9] {
        let (mut reader, _) = arriving(Box::new(Fails(given)), "a pipe", None).unwrap();
        let mut out = Vec::new();
        let e = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!((out.len(), e.to_string()), (given, "the pipe broke".into()));
        // that it is no Matroska file is not known where it broke too soon
        let Err(e) = arriving(Box::new(Fails(given)), "a pipe", Some(2)) else {
            panic!("a track of what has none");
        };
        let why = if given < 8 {
            "the pipe broke"
        } else {
            "is not one"
        };
        assert!(format!("{e:#}").ends_with(why), "{given}: {e:#}");
    }
}

/// The file is opened anew for every reader, and has to hold the track that
/// was chosen: by its number, and by its UID.
#[test]
fn a_file_that_changed_is_not_read_as_the_one_it_was() {
    let stream = fixture("truehd-20-44k.thd");
    let frames = mkv::frames(&stream, true);
    let bytes = film(&frames, 1, Lacing::None, 9, 10);
    let file = Temp::new("changed", &bytes);
    let source = Source::named(&file.0, None).unwrap();
    // two readers at once, neither moving the other
    let (mut one, mut other) = (source.open().unwrap(), source.open().unwrap());
    let mut head = vec![0; 3000];
    one.read_exact(&mut head).unwrap();
    assert!(read_by(&mut other, 999) == stream);
    assert!([head, read_by(one, 999)].concat() == stream);

    // the UID of track 2 is 1002
    let uid = el(0x73c5, &1002u16.to_be_bytes());
    let at = bytes.windows(uid.len()).position(|w| w == uid).unwrap();
    let mut changed = bytes;
    changed[at + uid.len() - 1] ^= 1;
    std::fs::write(&file.0, &changed).unwrap();
    let e = source.open().unwrap_err();
    assert!(
        e.to_string().contains("there is no track 2 (UID 1002)"),
        "{e}"
    );
    std::fs::write(&file.0, &stream).unwrap();
    let e = source.open().unwrap_err();
    assert!(e.to_string().contains("not a Matroska file"), "{e}");
}

/// Two readers of a damaged file find one damage, and what one of them has
/// not come to yet the other has not made undone.
#[test]
fn damage_is_counted_once_for_all_readers() {
    let stream = fixture("truehd-20-44k.thd");
    let frames = mkv::frames(&stream, true);
    let bad = el(
        SIMPLE_BLOCK,
        &[&[0x82, 0, 0, 0x04, 1][..], &[1, 2, 3]].concat(),
    );
    let (before, after) = frames.split_at(20);
    let block = |frame: &&[u8]| simple(2, 0, Lacing::None, &[frame]);
    let blocks = [
        before.iter().map(block).collect::<Vec<_>>().concat(),
        bad.clone(),
        after.iter().map(block).collect::<Vec<_>>().concat(),
        bad,
    ];
    let bytes = mkv::file(
        &[mkv::track(2, AUDIO, "A_TRUEHD", &[])],
        &[mkv::cluster(0, &blocks)],
    );
    let file = Temp::new("twice", &bytes);
    let source = Source::named(&file.0, None).unwrap();
    let track = source.track().unwrap();
    let damages = || track.to_json()["container"]["damages"].as_u64().unwrap();
    let end = || track.to_json()["container"]["end"].clone();
    assert_eq!((damages(), end()), (0, "not_reached".into()));
    let (mut one, mut other) = (source.open().unwrap(), source.open().unwrap());
    let mut half = vec![0; stream.len() / 2];
    one.read_exact(&mut half).unwrap();
    assert_eq!(damages(), 1);
    other.read_exact(&mut half).unwrap();
    assert_eq!((damages(), end()), (1, "not_reached".into()));
    assert!([half, read_by(one, 500)].concat() == stream);
    assert_eq!((damages(), end()), (2, "clean".into()));
    read_by(other, 700);
    read_by(source.open().unwrap(), 4096);
    assert_eq!((damages(), end()), (2, "clean".into()));
    let places = track.to_json()["container"]["damaged_at"].clone();
    assert_eq!(places.as_array().unwrap().len(), 2);
    assert!(track.is_faulty() && !track.is_cut());
}

/// What lies behind the end of the file is found by a reader that goes there,
/// and one that stops at the last byte of the track does not take it back.
#[test]
fn what_is_behind_the_file_stays_seen() {
    let stream = fixture("truehd-20-44k.thd");
    let frames = mkv::frames(&stream, true);
    let blocks: Vec<Vec<u8>> = frames
        .iter()
        .map(|frame| simple(2, 0, Lacing::None, &[frame]))
        .collect();
    let mut bytes = mkv::file(
        &[mkv::track(2, AUDIO, "A_TRUEHD", &[])],
        &[mkv::cluster(0, &blocks)],
    );
    bytes.extend([0x55; 40]);
    let file = Temp::new("behind", &bytes);
    let source = Source::named(&file.0, None).unwrap();
    let track = source.track().unwrap();
    read_by(source.open().unwrap(), 500);
    let seen = (track.to_json(), track.said());
    assert!(seen.0["container"]["data_after_segment"].is_u64());
    let mut reader = source.open().unwrap();
    reader.read_exact(&mut vec![0; stream.len()]).unwrap();
    assert_eq!((track.to_json(), track.said()), seen);
}

/// Of many damaged places the first are listed, and all are counted.
#[test]
fn many_damaged_places_are_counted_and_not_kept() {
    let stream = fixture("truehd-20-44k.thd");
    let first = mkv::frames(&stream, true)[0];
    let bad = el(
        SIMPLE_BLOCK,
        &[&[0x82, 0, 0, 0x04, 1][..], &[1, 2, 3]].concat(),
    );
    let blocks = [simple(2, 0, Lacing::None, &[first]), bad.repeat(1000)];
    let bytes = mkv::file(
        &[mkv::track(2, AUDIO, "A_TRUEHD", &[])],
        &[mkv::cluster(0, &blocks)],
    );
    let (reader, track) = arriving(Box::new(io::Cursor::new(bytes)), "a pipe", None).unwrap();
    assert!(read_by(reader, 4096) == first);
    let track: MkvTrack = track.unwrap();
    let file = track.to_json()["container"].clone();
    assert_eq!(file["damages"], 1000);
    assert_eq!(file["damaged_at"].as_array().unwrap().len(), 256);
    let said = track.said();
    assert_eq!(said.len(), 9);
    assert_eq!(said[8], "and at 992 more places");
}

/// The size of a walk, the places it was told, and its end.
type OfWalk = (u64, Vec<u64>, Option<u64>);

#[derive(Debug, Default)]
struct Told(Mutex<Vec<OfWalk>>);

#[derive(Debug, Clone)]
struct Listens(Arc<Told>);

struct Heard(Arc<Told>, usize);

impl Watcher for Listens {
    fn begin(&self, _what: &'static str, total: u64) -> Box<dyn Walk> {
        let mut walks = self.0.0.lock().unwrap();
        walks.push((total, Vec::new(), None));
        Box::new(Heard(Arc::clone(&self.0), walks.len() - 1))
    }

    fn wants_diagnostics(&self) -> bool {
        true
    }
}

impl Walk for Heard {
    fn at(&mut self, done: u64) {
        self.0.0.lock().unwrap()[self.1].1.push(done);
    }

    fn finish(&mut self, done: u64) {
        self.0.0.lock().unwrap()[self.1].2 = Some(done);
    }
}

/// A walk over a track is told how far it is in the file: a track is a small
/// part of a film, and does not lie in it evenly.
#[test]
fn a_walk_is_told_of_the_file_and_not_of_the_track() {
    let stream = fixture("truehd-20-44k.thd");
    let frames = mkv::frames(&stream, true);
    // most of the sound is in the first half of a file of 45 MB
    let (first, second) = frames.split_at(100);
    let block = |frame: &&[u8], picture: usize| {
        let picture = vec![0; picture];
        let picture = simple(1, 0, Lacing::None, &[&picture]);
        [picture, simple(2, 0, Lacing::None, &[frame])].concat()
    };
    let blocks: Vec<Vec<u8>> = first
        .iter()
        .map(|frame| block(frame, 200_000))
        .chain(second.iter().map(|frame| block(frame, 2_500_000)))
        .collect();
    let tracks = [
        mkv::track(1, VIDEO, "V_AV1", &[]),
        mkv::track(2, AUDIO, "A_TRUEHD", &uint(0x88, 1)),
    ];
    let bytes = mkv::file(&tracks, &[mkv::cluster(0, &blocks), el(CUES, &[7; 99])]);
    let size = bytes.len() as u64;
    let file = Temp::new("walk", &bytes);
    let told = Arc::new(Told::default());
    let source = Source::named(&file.0, None)
        .unwrap()
        .watched(Arc::new(Listens(Arc::clone(&told))));
    assert!(source.size().is_err(), "it is not known before the end");
    let mut walk = source.walk("reading", 0);
    let (mut reader, mut buf, mut done) = (source.open().unwrap(), vec![0; 512], 0);
    loop {
        let n = reader.read(&mut buf).unwrap() as u64;
        if n == 0 {
            break;
        }
        done += n;
        walk.at(done);
    }
    walk.finish(done);
    drop(walk);
    let (total, places, end) = told.0.lock().unwrap()[0].clone();
    assert_eq!(total, size);
    assert_eq!(end, Some(size));
    assert!(places.is_sorted() && places.iter().all(|&at| at <= size));
    let last = *places.last().unwrap();
    assert!(last > size / 2, "it stood at {last} of {size}");
    // a second walk is told as much, although the first has read the file
    source.walk("reading", 0).at(done);
    assert!(told.0.lock().unwrap()[1].1[0] > size / 2);
    assert!(source.watcher().unwrap().wants_diagnostics());
}

/// The calls of the library read a track as the commands do: the size is that
/// of the track, and a file that is cut or damaged is not clean.
#[test]
fn a_call_of_the_library_knows_the_file() {
    use oadec_engine::api::{self, VerifyOptions};
    use oadec_engine::{metadata, verify};
    for name in ["authored-scene.ec3", "authored-scene.mlp"] {
        let stream = fixture(name);
        let frames = mkv::frames(&stream, !name.ends_with("ec3"));
        let tracks = [mkv::track(
            2,
            AUDIO,
            if name.ends_with("ec3") {
                "A_EAC3"
            } else {
                "A_TRUEHD"
            },
            &[],
        )];
        let block = |frame: &&[u8]| simple(2, 0, Lacing::None, &[frame]);
        let blocks: Vec<u8> = frames.iter().flat_map(block).collect();
        let bad = el(
            SIMPLE_BLOCK,
            &[&[0x82, 0, 0, 0x04, 1][..], &[1, 2, 3]].concat(),
        );
        let index = el(CUES, &[7; 99]);
        let whole = mkv::file(
            &tracks,
            &[mkv::cluster(0, std::slice::from_ref(&blocks)), index],
        );
        let damaged = mkv::file(&tracks, &[mkv::cluster(0, &[blocks, bad])]);
        for (bytes, fault) in [
            (&whole[..], None),
            (
                &whole[..whole.len() - 9],
                Some("1 cut in the Matroska file, where the track ends"),
            ),
            (&damaged, Some("1 damaged places in the Matroska file")),
        ] {
            let file = Temp::new("library", bytes);
            let source = || Source::named(&file.0, None).unwrap();
            // every frame is there: the stream by itself is clean
            let sound = fault.is_none();
            let emdf = api::emdf(&source()).unwrap().json().unwrap();
            assert_eq!(emdf["bytes"], stream.len() as u64, "{name}");
            let more = Source::memory("more", [&stream[..], &[0; 5]].concat());
            let emdf = api::emdf(&more).unwrap().json().unwrap();
            assert_eq!(emdf["bytes"], stream.len() as u64 + 5, "{name}");
            assert!(api::oamd(&source()).unwrap().clean(), "{name}");
            assert_eq!(metadata(&source()).unwrap().clean(), sound, "{name}");
            let report = verify(&source(), &VerifyOptions::default()).unwrap();
            assert_eq!(report.clean, sound, "{name}");
            assert_eq!(report.first_problem.as_deref(), fault, "{name}");
            assert_eq!(report.info["clean"], sound, "{name}");
            let end = if fault.is_some_and(|words| words.contains("cut")) {
                "cut"
            } else {
                "clean"
            };
            assert_eq!(report.info["track"]["container"]["end"], end, "{name}");
        }
    }
}

/// What a decode of the library finds has the damage of the file in it, once,
/// with the samples and with the objects of either family; the same frames
/// from no file have none.
#[test]
fn the_findings_of_a_decode_have_the_file_once() {
    use oadec_engine::api::{
        ObjectOptions, PcmBytes, PcmOptions, Verdict, decode_objects, decode_pcm,
    };
    let dir = std::env::temp_dir().join(format!("oadec-mkv-findings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, codec) in [
        ("authored-scene.ec3", "A_EAC3"),
        ("authored-scene.mlp", "A_TRUEHD"),
    ] {
        let stream = fixture(name);
        let block = |frame: &&[u8]| simple(2, 0, Lacing::None, &[frame]);
        let blocks: Vec<u8> = mkv::frames(&stream, codec == "A_TRUEHD")
            .iter()
            .flat_map(block)
            .collect();
        let bad = el(
            SIMPLE_BLOCK,
            &[&[0x82, 0, 0, 0x04, 1][..], &[1, 2, 3]].concat(),
        );
        let bytes = mkv::file(
            &[mkv::track(2, AUDIO, codec, &[])],
            &[mkv::cluster(0, &[blocks, bad])],
        );
        let file = Temp::new("found", &bytes);
        let found = |source: &Source| {
            let (pcm, objects) = (PcmOptions::default(), ObjectOptions::default());
            let mut samples = PcmBytes::default();
            let pcm = decode_pcm(source, &pcm, &mut samples, &mut io::sink()).unwrap();
            let base = dir.join("out");
            let objects = decode_objects(source, &base, &objects, &mut io::sink()).unwrap();
            [pcm.findings().unwrap(), objects.findings().unwrap()]
        };
        for findings in found(&Source::memory("frames", stream)) {
            assert_eq!(findings.verdict(), Verdict::Clean, "{name}");
        }
        for findings in found(&Source::named(&file.0, None).unwrap()) {
            assert_eq!(findings.verdict(), Verdict::Faulty, "{name}");
            assert_eq!(
                findings.entries(),
                ["1 damaged places in the Matroska file"],
                "{name}"
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
