//! A track of an MP4 file through the source layer: the bytes of the stream,
//! however it lies in the file and however it is read; what the file is found
//! to be missing, once; and when it says its sound is heard.

use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use oadec_engine::source::{Container, ContainerTrack, Source, arriving, opened};
use serde_json::{Value, json};

#[path = "support/mp4_film.rs"]
mod mp4_film;
use mp4_film::mp4::{self, sized, table};
use mp4_film::{
    NORMAL, Sound, edits, film, film_listed_last, head, listed, missized, part, parts, sound,
};

fn fixture(name: &str) -> Vec<u8> {
    let of = |dir| Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    std::fs::read(of("../oadec-cli/tests/fixtures"))
        .or_else(|_| std::fs::read(of("../oadec-eac3/tests/fixtures")))
        .unwrap()
}

fn sound_of(name: &str) -> Sound {
    sound(name, &fixture(name))
}

/// A file that is removed when the test is done with it.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("oadec-mp4-{tag}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }

    fn source(&self) -> Source {
        Source::named(&self.0, None).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Reads to the end into buffers of `len` bytes, of which only the last may
/// be left short.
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
struct Dribble(Cursor<Vec<u8>>, usize);

impl Read for Dribble {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

/// The track of `file` read from a pipe, and its bytes.
fn piped(file: &[u8]) -> (Vec<u8>, ContainerTrack) {
    let pipe = Dribble(Cursor::new(file.to_vec()), 1013);
    let (reader, track) = arriving(pipe, "a pipe", None).unwrap();
    (read_by(reader, 65_536), track.expect("a track"))
}

/// What a report says of the file, and the lines of the run, of `file` read
/// to its end: the same from a pipe and by the name of the file.
fn told(file: &[u8]) -> (Value, Vec<String>) {
    let (_, of_pipe) = piped(file);
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = Temp::new(&format!("told-{next}"), file);
    let source = temp.source();
    read_by(source.open().unwrap(), 4 << 20);
    let of_file = source.track().unwrap();
    assert_eq!(of_file.to_json(), of_pipe.to_json());
    assert_eq!(of_file.said(), of_pipe.said());
    (of_file.to_json()["container"].clone(), of_file.said())
}

#[test]
fn r21_p5_a_track_is_the_stream_however_it_lies_in_the_file() {
    for name in [
        "truehd-51-88k.thd",
        "authored-scene.ec3",
        "authored-scene.mlp",
        "ac3-20-coupled.ac3",
    ] {
        let stream = fixture(name);
        let of = sound_of(name);
        let mut files = vec![
            (film_listed_last(&of), false),
            ([head(&of), parts(&of, 7).concat()].concat(), true),
        ];
        for (each, picture) in [(1, 0), (3, 700), (40, 70_000)] {
            let (mut traks, media) = listed(&of, each, picture);
            if picture == 0 {
                traks.remove(0);
            }
            files.push((mp4::first(&traks, &[], &media), true));
        }
        for (k, (bytes, of_pipe)) in files.into_iter().enumerate() {
            let file = Temp::new("lies", &bytes);
            let source = file.source();
            assert_eq!(source.track().unwrap().container(), Container::Mp4);
            assert!(source.name().ends_with(" (track 2)"));
            for len in [1, 977, 65_536, 4 << 20] {
                let read = read_by(source.open().unwrap(), len);
                assert!(read == stream, "{name}, {k}, {len}");
            }
            let open = std::fs::File::open(&file.0).unwrap();
            let (reader, track) = opened(open, "a file", None).unwrap();
            assert!(track.is_some());
            assert!(read_by(reader, 977) == stream, "{name}, {k}, opened");
            if of_pipe {
                assert!(piped(&bytes).0 == stream, "{name}, {k}, from a pipe");
            }
        }
    }
}

/// Which file it is is in its first bytes.
#[test]
fn r21_p5_a_file_is_told_by_its_first_bytes() {
    let mp4 = film(&sound_of("authored-scene.ec3"));
    assert_eq!(Container::of(&mp4[..8]), Some(Container::Mp4));
    let matroska = [0x1a, 0x45, 0xdf, 0xa3, 0x40, 0, 0, 0];
    assert_eq!(Container::of(&matroska), Some(Container::Matroska));
    for name in [
        "truehd-51-88k.thd",
        "authored-scene.ec3",
        "ac3-20-coupled.ac3",
    ] {
        assert_eq!(Container::of(&fixture(name)[..8]), None);
        assert_eq!(Container::of(&[]), None);
    }
    // the size of a box can be the first bytes of a syncframe, and its type
    // the rest of its header
    for kind in [
        b"free", b"skip", b"wide", b"pdin", b"sidx", b"moov", b"moof", b"ftyp", b"styp",
    ] {
        let head = |size: [u8; 4]| [&size[..], kind].concat();
        assert_eq!(Container::of(&head([0x0b, 0x77, 2, 0xfc])), None);
        let of_a_size = Container::of(&head([0x0b, 0x78, 2, 0xfc]));
        assert_eq!(of_a_size, Some(Container::Mp4));
    }
    // media data of that size there can be
    let media = [0x0b, 0x77, 2, 0xfc, b'm', b'd', b'a', b't'];
    assert_eq!(Container::of(&media), Some(Container::Mp4));
    let said = [Container::Matroska, Container::Mp4].map(|of| of.to_string());
    assert_eq!(said, ["Matroska", "MP4"]);
}

/// The file is opened anew for every reader, and has to hold the track that
/// was chosen: by its number and its codec.
#[test]
fn r21_p5_a_file_that_changed_is_not_read_as_the_one_it_was() {
    let of = sound_of("authored-scene.ec3");
    let bytes = film(&of);
    let file = Temp::new("changed", &bytes);
    let source = file.source();
    let mut ac3 = of.clone();
    ac3.codec = b"ac-3";
    std::fs::write(&file.0, film(&ac3)).unwrap();
    let e = source.open().unwrap_err().to_string();
    assert!(e.contains("track 2"), "{e}");
    std::fs::write(&file.0, fixture("authored-scene.ec3")).unwrap();
    let e = source.open().unwrap_err().to_string();
    assert!(e.contains("not an MP4 file"), "{e}");
}

/// Damage that is read past is counted once for all readers, and every byte
/// of the samples is given.
#[test]
fn r21_p5_damage_is_counted_once_for_all_readers() {
    let name = "truehd-20-44k.thd";
    let of = missized(&sound_of(name), 20);
    let (bytes, stream) = (film(&of), fixture(name));
    let file = Temp::new("twice", &bytes);
    let source = file.source();
    let track = source.track().unwrap();
    for _ in 0..2 {
        assert!(read_by(source.open().unwrap(), 500) == stream);
        let of_file = track.to_json()["container"].clone();
        assert_eq!(
            (&of_file["damages"], &of_file["end"]),
            (&json!(2), &json!("clean"))
        );
        let places = of_file["damaged_at"].as_array().unwrap();
        assert_eq!(places.len(), 2);
        let at = places[0]["offset"].as_u64().unwrap() as usize;
        assert!(bytes[at..].starts_with(&of.samples[20]));
        assert_eq!(
            places[0]["fault"],
            "a sample whose size is not that of the frames in it"
        );
    }
    assert!(track.is_faulty() && !track.is_cut());
}

/// What one reader was told behind the end of the track another one that stops
/// there does not take back, whichever of them reads first.
#[test]
fn r21_p5_a_reader_that_stops_at_the_last_byte_takes_nothing_back() {
    let of = sound_of("truehd-20-44k.thd");
    let stream = fixture("truehd-20-44k.thd");
    let mut bytes = film(&of);
    bytes.extend(sized(b"free", 3, &[0; 40]));
    let file = Temp::new("behind", &bytes);
    let source = file.source();
    let track = source.track().unwrap();
    let stops = |source: &Source| {
        let mut reader = source.open().unwrap();
        reader.read_exact(&mut vec![0; stream.len()]).unwrap();
    };
    stops(&source);
    assert!(!track.is_faulty());
    read_by(source.open().unwrap(), 500);
    let seen = (track.to_json(), track.said());
    assert_eq!(seen.0["container"]["damages"], 1);
    stops(&source);
    assert!(track.is_faulty());
    assert_eq!((track.to_json(), track.said()), seen);
}

/// The three ways a file ends otherwise than its track does.
#[test]
fn r21_p5_a_cut_ends_the_track_and_a_fault_behind_it_does_not() {
    let of = sound_of("truehd-20-44k.thd");
    let stream = fixture("truehd-20-44k.thd");
    let whole = film(&of);

    let cut = &whole[..whole.len() - 9];
    let (bytes, track) = piped(cut);
    assert!(stream.starts_with(&bytes) && bytes.len() == stream.len() - 9);
    assert!(track.is_cut() && track.is_faulty());
    let (file, said) = told(cut);
    assert_eq!(
        (&file["end"], &file["cut_at"]),
        (&json!("cut"), &json!(cut.len()))
    );
    let words = format!("the MP4 input is cut: it ends at byte {},", cut.len());
    assert!(said.len() == 1 && said[0].starts_with(&words), "{said:?}");

    let mut fragments = parts(&of, 40);
    let bad = fragments.len() - 1;
    fragments[bad] = [sized(b"free", 3, &[0; 40]), fragments[bad].clone()].concat();
    let damaged = [head(&of), fragments.concat()].concat();
    let (bytes, track) = piped(&damaged);
    assert!(stream.starts_with(&bytes) && bytes.len() < stream.len());
    assert!(track.is_cut() && track.is_faulty());
    let (file, _) = told(&damaged);
    assert_eq!(
        (&file["end"], &file["damages"]),
        (&json!("damaged"), &json!(1))
    );
    assert_eq!(
        file["damaged_at"][0]["fault"],
        "a box size that is not valid"
    );

    // the tables say that nothing of the track is behind them
    for (bad, end, damages) in [
        (sized(b"free", 3, &[0; 40]), Value::Null, 1),
        (sized(b"free", 999, &[0; 40]), json!(whole.len() + 48), 0),
    ] {
        let behind = [&whole[..], &bad].concat();
        let (bytes, track) = piped(&behind);
        assert!(bytes == stream);
        assert!(!track.is_cut() && track.is_faulty());
        let (file, said) = told(&behind);
        assert_eq!(file["end"], "clean");
        assert_eq!((&file["cut_at"], &file["damages"]), (&end, &json!(damages)));
        assert_eq!(file["damaged_at"].as_array().unwrap().len(), damages);
        assert!(
            said[0].ends_with(", behind the end of the track"),
            "{said:?}"
        );
        let mut findings = oadec_engine::integrity::Findings::default();
        track.note(&mut findings);
        let what = if damages == 1 { "damaged place" } else { "cut" };
        let words = format!("1 {what} in the MP4 file, behind the track");
        assert_eq!(findings.entries(), [words]);
    }
    let (file, said) = told(&whole);
    assert_eq!(
        (&file["end"], &file["damages"]),
        (&json!("clean"), &json!(0))
    );
    assert!(said.is_empty(), "{said:?}");
}

/// Before the first byte of the track either is an error.
#[test]
fn r21_p5_a_fault_before_any_sound_is_an_error() {
    let of = sound_of("truehd-20-44k.thd");
    let nothing = [head(&of), sized(b"free", 3, &[0; 40])].concat();
    let cut = {
        let all = [head(&of), part(&of.samples[..9], 0)].concat();
        let media = of.samples[..9].concat().len();
        all[..all.len() - media].to_vec()
    };
    for (bytes, why) in [(nothing, "a box size that is not valid"), (cut, "is cut")] {
        let file = Temp::new("silent", &bytes);
        let mut reader = file.source().open().unwrap();
        let e = reader.read(&mut [0; 99]).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }
}

/// What a decode of the library finds has the damage of the file in it, once,
/// with the samples and with the objects of either family.
#[test]
fn r21_p5_the_findings_of_a_decode_have_the_file_once() {
    use oadec_engine::api::{
        ObjectOptions, PcmBytes, PcmOptions, Verdict, decode_objects, decode_pcm,
    };
    let dir = std::env::temp_dir().join(format!("oadec-mp4-findings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["authored-scene.ec3", "authored-scene.mlp"] {
        let of = sound_of(name);
        let behind = [film(&of), sized(b"free", 3, &[0; 40])].concat();
        for (bytes, words) in [
            (film(&of), None),
            (
                film(&missized(&of, 5)),
                Some("2 damaged places in the MP4 file"),
            ),
            (
                behind,
                Some("1 damaged place in the MP4 file, behind the track"),
            ),
        ] {
            let file = Temp::new("found", &bytes);
            let source = file.source();
            let (pcm, objects) = (PcmOptions::default(), ObjectOptions::default());
            let mut samples = PcmBytes::default();
            let pcm = decode_pcm(&source, &pcm, &mut samples, &mut io::sink()).unwrap();
            let base = dir.join("out");
            let objects = decode_objects(&source, &base, &objects, &mut io::sink()).unwrap();
            for findings in [pcm.findings().unwrap(), objects.findings().unwrap()] {
                let faulty = findings.verdict() == Verdict::Faulty;
                assert_eq!(faulty, words.is_some(), "{name}");
                let words: Vec<&str> = words.into_iter().collect();
                assert_eq!(findings.entries(), words, "{name}");
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The film with this edit list for its sound.
fn edited(of: &Sound, entries: &[[i32; 3]]) -> Vec<u8> {
    let (mut traks, media) = listed(of, 3, 700);
    traks[1].edts = edits(entries);
    mp4::first(&traks, &[], &media)
}

/// The edit list is told and not applied: the bytes are all there, and what
/// it moves is the time they are heard at.
#[test]
fn r21_p5_an_edit_list_moves_the_time_and_not_the_sound() {
    let name = "authored-scene.mlp";
    let mut of = sound_of(name);
    // so that it is no whole number of the list's ticks
    of.samples.pop();
    let stream = of.samples.concat();
    let units = of.samples.len() as i64;
    assert_ne!(units * 40_000 % 48_000, 0);
    let long = units * 40_000 / 48_000 + 1;
    let long = i32::try_from(long).unwrap();
    let not_applied = "the edit list of the track is not applied, and every sample is given: a \
                       player";
    type Case<'a> = (&'a [[i32; 3]], i64, Option<String>);
    let cases: [Case; 6] = [
        (&[[long, 0, NORMAL]], 0, None),
        // which ends as near to the sound as its ticks can say
        (&[[long - 1, 0, NORMAL]], 0, None),
        // a list that leaves its length open
        (&[[0, 0, NORMAL]], 0, None),
        (
            &[[500, -1, NORMAL], [long, 0, NORMAL]],
            500_000_000,
            Some(format!("{not_applied} puts the sound off by 0.500000 s")),
        ),
        (
            &[[long, 480, NORMAL]],
            -10_000_000,
            Some(format!("{not_applied} leaves out the first 0.010000 s")),
        ),
        (
            &[
                [250, -1, NORMAL],
                [250, -1, NORMAL],
                [long - 100, 480, NORMAL],
            ],
            490_000_000,
            None,
        ),
    ];
    for (k, (entries, first, line)) in cases.into_iter().enumerate() {
        let bytes = edited(&of, entries);
        assert!(piped(&bytes).0 == stream, "{k}");
        let (file, said) = told(&bytes);
        assert_eq!(file["edits"]["count"], entries.len(), "{k}");
        assert_eq!(file["edits"]["timescale"], 1000, "{k}");
        let last = &file["edits"]["entries"][entries.len() - 1];
        let [duration, time, _] = entries[entries.len() - 1];
        assert_eq!(
            *last,
            json!({"duration": duration, "media_time": time, "rate": 1.0})
        );
        assert_eq!(file["timestamps"]["first_ns"], first, "{k}");
        assert_eq!(file["timestamps"]["gaps"], 0, "{k}");
        if first == 0 {
            assert!(said.is_empty(), "{k}: {said:?}");
        } else if let Some(line) = line {
            assert_eq!(said[0], line, "{k}");
        } else {
            // the list ends 100 ms, less the 10 ms it leaves out, early
            let ends = units as f64 / 1200.0 - (f64::from(long - 100) / 1000.0 + 0.01);
            let words = format!("leaves out the last {ends:.6} s");
            assert!(said[0].ends_with(&words), "{words}: {said:?}");
            assert!(said[0].contains("puts the sound off by 0.500000 s, leaves out the first"));
        }
    }
    let (file, _) = told(&film(&of));
    assert_eq!(file["edits"], Value::Null);

    // what is left out at the end is known when the end of the sound is
    let half = edited(&of, &[[long / 4, 0, NORMAL]]);
    let (mut reader, track) = arriving(Cursor::new(half.clone()), "a pipe", None).unwrap();
    let track = track.unwrap();
    reader.read_exact(&mut vec![0; stream.len() / 2]).unwrap();
    assert!(track.said().is_empty(), "{:?}", track.said());
    let said = piped(&half[..half.len() - 9]).1.said();
    assert_eq!(said.len(), 1, "{said:?}");
    let said = piped(&half).1.said();
    assert!(
        said[0].contains("a player leaves out the last "),
        "{said:?}"
    );
}

/// The times of a part of a longer track do not begin at 0. What a list leaves
/// out is what lies before the time it begins with, and that can be nothing.
#[test]
fn r21_p5_what_an_edit_list_leaves_out_is_counted_from_the_first_sample() {
    let of = sound_of("authored-scene.ec3");
    let start = 480_000;
    for (time, first, line) in [
        (start, 0, None),
        (start - 48_000, 1_000_000_000, None),
        (
            start + 480,
            -10_000_000,
            Some("a player leaves out the first 0.010000 s"),
        ),
    ] {
        let mut trak = mp4::Trak::new(mp4_film::TRACK, of.codec, &[], 1);
        trak.mdhd = mp4::mdhd(of.timescale);
        trak.edts = edits(&[[0, time, NORMAL]]);
        let more = mp4::mvex(&[[mp4_film::TRACK, 1, of.ticks, 0]]);
        let head = mp4::first(&[trak], &more, &[]);
        let bytes = [head, part(&of.samples, start as u64)].concat();
        let (file, said) = told(&bytes);
        assert_eq!(file["timestamps"]["first_ns"], first, "{time}");
        let of_list = said.iter().find(|line| line.contains("edit list"));
        match line {
            Some(line) => assert!(of_list.unwrap().ends_with(line), "{said:?}"),
            None => assert_eq!(of_list, None, "{time}"),
        }
    }
}

/// A list that moves the sound once, but further than there are nanoseconds
/// for, is told as that.
#[test]
fn r21_p5_an_edit_list_that_moves_the_sound_by_centuries_says_so() {
    let of = sound_of("authored-scene.ec3");
    let (mut traks, media) = listed(&of, 3, 700);
    let entries = [
        2_u32.to_be_bytes().to_vec(),
        10_000_000_000_000_u64.to_be_bytes().to_vec(),
        (-1_i64).to_be_bytes().to_vec(),
        0x1_0000_u32.to_be_bytes().to_vec(),
        [0; 16].to_vec(),
        0x1_0000_u32.to_be_bytes().to_vec(),
    ];
    traks[1].edts = mp4::bx(b"edts", &mp4::full(b"elst", 1, 0, &entries.concat()));
    let (file, said) = told(&mp4::first(&traks, &[], &media));
    let why = "the edit list of the track moves the sound by more than three centuries";
    assert_eq!(file["timestamps"]["why_not"], why);
    assert_eq!(said.len(), 1, "{said:?}");
    let words = "and it moves the sound by more than three centuries, so nothing is said";
    assert!(
        said[0].starts_with("warning: ") && said[0].contains(words),
        "{said:?}"
    );
}

/// A file without any track is asked for one by what numbers it.
#[test]
fn r21_p5_a_file_without_tracks_has_no_track_id() {
    let file = Temp::new("empty", &mp4::first(&[], &[], &[]));
    let e = Source::named(&file.0, Some(1)).unwrap_err().to_string();
    assert!(
        e.ends_with("has no track 1; --track takes the track_ID. It has no audio track."),
        "{e}"
    );
}

/// The bytes of `film` without the box that says how long its ticks are.
fn without_ticks(mut film: Vec<u8>) -> Vec<u8> {
    let at = film.windows(4).position(|w| w == b"mvhd").unwrap();
    film[at..at + 4].copy_from_slice(b"free");
    film
}

/// Durations of an unknown length move nothing, and a list without any says
/// enough by itself.
#[test]
fn r21_p5_an_edit_list_in_ticks_of_no_length_is_read_where_none_counts() {
    let of = sound_of("authored-scene.mlp");
    let (file, said) = told(&without_ticks(edited(&of, &[[0, 480, NORMAL]])));
    assert_eq!(file["edits"]["timescale"], Value::Null);
    assert_eq!(file["timestamps"]["first_ns"], -10_000_000);
    assert!(
        said[0].contains("leaves out the first 0.010000 s"),
        "{said:?}"
    );
    let list = [[500, -1, NORMAL], [0, 0, NORMAL]];
    let (file, said) = told(&without_ticks(edited(&of, &list)));
    assert_eq!(file["timestamps"]["first_ns"], Value::Null);
    assert!(said[0].starts_with("warning: the edit list"), "{said:?}");
}

/// A list that does more than move the sound once is told, and no timestamp
/// is held against the sound by it.
#[test]
fn r21_p5_nothing_is_said_of_the_sound_by_an_edit_list_that_is_not_read() {
    let of = sound_of("authored-scene.mlp");
    // of which the first 64 are kept, and they alone would be read
    let mut long = vec![[1, -1, NORMAL]; 63];
    long.extend([[100, 0, NORMAL]; 2]);
    let cases: [&[[i32; 3]]; 6] = [
        &long,
        &[[100, 0, NORMAL], [100, 9600, NORMAL]],
        &[[100, 0, NORMAL / 2]],
        &[[100, -1, NORMAL]],
        &[[100, 0, NORMAL], [100, -1, NORMAL]],
        &[[100, -2, NORMAL]],
    ];
    for entries in cases {
        let bytes = edited(&of, entries);
        assert!(piped(&bytes).0 == of.samples.concat());
        let (file, said) = told(&bytes);
        let lines = said.iter().filter(|line| line.starts_with("warning: "));
        assert_eq!(lines.count(), 1, "{entries:?}: {said:?}");
        assert!(said[0].contains("nothing is said of where that lies beside the picture"));
        let of = &file["timestamps"];
        let why = "the edit list of the track does more than move the sound once";
        assert_eq!(of["why_not"], why, "{entries:?}");
        assert_eq!(said.len(), 1, "{entries:?}: {said:?}");
        assert_eq!(
            (&of["first_ns"], &of["drift_ns"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!((&of["blocks"], &of["gaps"]), (&json!(0), &json!(0)));
        let mut findings = oadec_engine::integrity::Findings::default();
        piped(&bytes).1.note(&mut findings);
        assert!(findings.entries().is_empty(), "it is no fault");
    }
}

/// The times of the samples are held against the sound, those of the tables
/// and those of the fragments.
#[test]
fn r21_p5_the_times_of_the_samples_are_held_against_the_sound() {
    let of = sound_of("truehd-20-44k.thd");
    let units = of.samples.len();
    let (file, said) = told(&film(&of));
    let times = &file["timestamps"];
    assert_eq!(times["why_not"], Value::Null, "{times}");
    assert_eq!(times["basis"], "units");
    assert_eq!(times["blocks"], units.div_ceil(3));
    assert_eq!(times["tick_ns"], 1_000_000_000_u64.div_ceil(44_100));
    assert_eq!(
        times["sound_ns"],
        units as u64 * 40 * 1_000_000_000 / 44_100
    );
    assert_eq!((&times["gaps"], &times["overlaps"]), (&json!(0), &json!(0)));
    assert!(said.is_empty(), "{said:?}");

    // half a second later from the third fragment on
    let mut fragments: Vec<Vec<u8>> = Vec::new();
    for (k, samples) in of.samples.chunks(40).enumerate() {
        let later = if k < 2 { 0 } else { 22_050 };
        fragments.push(part(samples, k as u64 * 1600 + later));
    }
    let (file, said) = told(&[head(&of), fragments.concat()].concat());
    let times = &file["timestamps"];
    assert_eq!(times["gaps"], 1, "{times}");
    let gap = times["steps"][0]["length_ns"].as_i64().unwrap();
    assert!((gap - 500_000_000).abs() <= 22_676, "{gap}");
    let line = said
        .iter()
        .find(|line| line.starts_with("timestamps: 1 gap"));
    assert!(line.is_some(), "{said:?}");

    // a table entry of its own for the samples behind a pause
    let (mut traks, media) = listed(&of, 3, 0);
    let long = units as u32 - 30;
    traks[1].stts = table(b"stts", 3, &[29, 40, 1, 40 + 44_100, long, 40]);
    let (file, _) = told(&mp4::first(&traks[1..], &[], &media));
    let times = &file["timestamps"];
    assert_eq!(
        (&times["gaps"], &times["gaps_ns"]),
        (&json!(1), &json!(1_000_000_000))
    );
}

/// The syncframes of the AC-3 family are held against the times as well.
#[test]
fn r21_p5_the_times_of_syncframes_are_held_against_the_sound() {
    for name in ["authored-scene.ec3", "ac3-20-coupled.ac3"] {
        let of = sound_of(name);
        let ms = of.samples.len() as u64 * 32;
        let (file, said) = told(&film(&of));
        let times = &file["timestamps"];
        assert_eq!(
            (&times["why_not"], &times["basis"]),
            (&Value::Null, &json!("units"))
        );
        assert_eq!(times["sound_ns"], ms * 1_000_000, "{name}");
        assert_eq!((&times["gaps"], &times["drift_ns"]), (&json!(0), &json!(0)));
        assert!(said.is_empty(), "{said:?}");
        let parts = of.samples.chunks(4).enumerate().map(|(k, samples)| {
            let later = if k < 2 { 0 } else { 4800 };
            part(samples, k as u64 * 4 * 1536 + later)
        });
        let parts: Vec<Vec<u8>> = parts.collect();
        let (file, _) = told(&[head(&of), parts.concat()].concat());
        let times = &file["timestamps"];
        assert_eq!(
            (&times["gaps"], &times["gaps_ns"]),
            (&json!(1), &json!(100_000_000))
        );
    }
}

/// As many chunks as can lie in what is read at a time are all held against
/// the sound.
#[test]
fn r21_p5_no_time_of_a_small_chunk_is_lost() {
    let mut of = sound_of("authored-scene.mlp");
    let once = of.samples.clone();
    while of.samples.len() < 10_000 {
        of.samples.extend_from_slice(&once);
    }
    let (traks, media) = listed(&of, 1, 0);
    assert!(media.len() / of.samples.len() * 4096 < 4 << 20);
    let (file, _) = told(&mp4::first(&traks[1..], &[], &media));
    let times = &file["timestamps"];
    assert_eq!(
        (&times["blocks"], &times["gaps"]),
        (&json!(of.samples.len()), &json!(0))
    );
}

/// The boxes a file does not have at its top are a warning: one of them can
/// have been a fragment.
#[test]
fn r21_p5_unknown_boxes_are_a_warning_and_no_fault() {
    let of = sound_of("truehd-20-44k.thd");
    let mut fragments = parts(&of, 40);
    let gone = fragments[1].windows(4).position(|w| w == b"moof").unwrap();
    fragments[1][gone..gone + 4].copy_from_slice(b"mo\0f");
    let bytes = [head(&of), fragments.concat()].concat();
    let (file, said) = told(&bytes);
    assert_eq!(
        (&file["unknown_boxes"], &file["end"]),
        (&json!(1), &json!("clean"))
    );
    assert_eq!(file["format"], "MP4");
    assert!(
        said[0].starts_with("warning: 1 boxes of a type an MP4 file does not have there"),
        "{said:?}"
    );
    assert!(!piped(&bytes).1.is_faulty());
}
