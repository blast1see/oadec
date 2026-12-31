//! A track of a Matroska file is the stream it holds.
//!
//! Every command that reads a stream reads a track of a Matroska file as well,
//! from the file and from a pipe: what it reports and delivers of the track is
//! what it does of the stream by itself. What differs is said here too: which
//! track is read, and what a file that is cut or damaged comes to.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
#[path = "support/schema.rs"]
mod schema;
use mkv::{
    AUDIO, CLUSTER, CUES, Lacing, SIMPLE_BLOCK, TIMESTAMP, VIDEO, VOID, el, el_sized, el_unknown,
    simple, uint,
};

const NAME: u32 = 0x536e;
const DEFAULT: u32 = 0x88;

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run oadec")
}

/// Runs `oadec` with `bytes` on its standard input, through a pipe.
fn piped(args: &[&str], bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().expect("a pipe");
    let bytes = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        // a command that refuses the file ends without reading all of it
        let _ = stdin.write_all(&bytes);
    });
    let out = child.wait_with_output().expect("waited");
    writer.join().expect("the writer ended");
    out
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn said(out: &Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

/// A directory of a test, removed when the test has passed.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oadec-matroska-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn at(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn file(&self, name: &str, bytes: &[u8]) -> String {
        std::fs::write(self.0.join(name), bytes).unwrap();
        self.at(name)
    }

    /// An empty directory in it.
    fn empty(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let of = |dir| Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    std::fs::read(of("tests/fixtures"))
        .or_else(|_| std::fs::read(of("../oadec-eac3/tests/fixtures")))
        .unwrap()
}

const FIXTURES: [&str; 6] = [
    "authored-scene.ec3",
    "authored-scene.mlp",
    "truehd-20-44k.thd",
    "truehd-51-88k.thd",
    "mlp-51-96k.mlp",
    "ac3-20-coupled.ac3",
];

fn is_ac3(name: &str) -> bool {
    name.ends_with("c3")
}

fn codec(name: &str) -> &'static str {
    match name.rsplit_once('.').unwrap().1 {
        "ac3" => "A_AC3",
        "ec3" => "A_EAC3",
        _ => "A_TRUEHD",
    }
}

/// The frames of the stream `name`.
fn frames<'a>(name: &str, stream: &'a [u8]) -> Vec<&'a [u8]> {
    if codec(name) != "A_AC3" {
        return mkv::frames(stream, !is_ac3(name));
    }
    let mut rest = stream;
    let mut frames = Vec::new();
    while !rest.is_empty() {
        let header = oadec_eac3::FrameHeader::parse(rest).unwrap();
        let (frame, after) = rest.split_at(header.frame_bytes);
        frames.push(frame);
        rest = after;
    }
    frames
}

/// When the frame `frame` of the stream `name` is heard, in milliseconds.
fn heard_at(name: &str, frame: usize) -> u64 {
    // 40 samples at 48 kHz, and as long at twice that; at 44.1 kHz; or 1536
    let (samples, rate) = match name {
        _ if is_ac3(name) => (1536, 48_000),
        "truehd-20-44k.thd" | "truehd-51-88k.thd" => (40, 44_100),
        _ => (40, 48_000),
    };
    (frame as u64 * samples * 1000 + rate / 2) / rate
}

/// Clusters of the frames of the stream `name` as track 2, some to a block,
/// between blocks of a video track that hold frames of the same stream.
fn clusters(name: &str, stream: &[u8]) -> Vec<Vec<u8>> {
    let frames = frames(name, stream);
    let blocks: Vec<Vec<u8>> = frames
        .chunks(3)
        .enumerate()
        .map(|(k, frames)| {
            let lacing = if frames.len() > 1 {
                Lacing::Ebml
            } else {
                Lacing::None
            };
            let at = (heard_at(name, 3 * k) - heard_at(name, 3 * (k / 8 * 8))) as i16;
            let picture = simple(1, at, Lacing::None, &frames[..1]);
            [picture, simple(2, at, lacing, frames)].concat()
        })
        .collect();
    blocks
        .chunks(8)
        .enumerate()
        .map(|(k, blocks)| mkv::cluster(heard_at(name, 24 * k), blocks))
        .collect()
}

fn tracks(name: &str) -> Vec<Vec<u8>> {
    vec![
        mkv::track(1, VIDEO, "V_MPEGH/ISO/HEVC", &[]),
        mkv::track(2, AUDIO, codec(name), &[]),
    ]
}

/// The stream `name` as the only audio track of a file with an index at its
/// end.
fn wrapped(name: &str) -> Vec<u8> {
    let mut parts = clusters(name, &fixture(name));
    parts.push(el(CUES, &[7; 300]));
    mkv::file(&tracks(name), &parts)
}

/// A report without what the clock put in it, what it calls its stream, and
/// the track.
fn steady(value: &mut Value, names: &[&str]) {
    match value {
        Value::Object(map) => {
            map.remove("seconds");
            map.remove("realtime_factor");
            map.values_mut().for_each(|v| steady(v, names));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| steady(v, names)),
        Value::String(s) if names.contains(&s.as_str()) => "THE STREAM".clone_into(s),
        _ => {}
    }
}

fn parsed(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(out)))
}

/// The files of a directory, by name.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_report_of_a_track_is_the_report_of_its_stream() {
    let dir = Dir::new("reports");
    for name in FIXTURES {
        let raw = dir.file(name, &fixture(name));
        let bytes = wrapped(name);
        let film = dir.file("film.bin", &bytes);
        let (of_file, of_pipe) = (format!("{film} (track 2)"), "<stdin> (track 2)");
        let mut commands = vec![
            vec!["info"],
            vec!["verify"],
            vec!["verify", "--decode"],
            vec!["emdf"],
            vec!["oamd"],
            vec!["au", "--index", "5"],
        ];
        if is_ac3(name) {
            commands.push(vec!["eac3-blocks", "--frame", "3"]);
        }
        for command in commands {
            let at = format!("{command:?} of {name}");
            let ask = |file: &str, json: bool| {
                let mut args = command.clone();
                args.push(file);
                if json {
                    args.push("--json");
                }
                if file == "-" {
                    piped(&args, &bytes)
                } else {
                    run(&args)
                }
            };
            // `au` reads what comes in as TrueHD, whatever it is
            let from = if command[0] == "au" && is_ac3(name) {
                vec![&film[..]]
            } else {
                vec![&film[..], "-"]
            };
            for file in from {
                if command[0] != "eac3-blocks" {
                    let (stream, track) = (ask(&raw, true), ask(file, true));
                    assert_eq!(track.status.code(), stream.status.code(), "{at}");
                    let (mut stream, mut track) = (parsed(&stream), parsed(&track));
                    let of = track.as_object_mut().unwrap().remove("track").expect(&at);
                    assert_eq!(of["number"], 2, "{at}");
                    let called = match codec(name) {
                        "A_AC3" => "AC-3",
                        "A_EAC3" => "E-AC-3",
                        _ => "TrueHD",
                    };
                    assert_eq!(of["codec_id"], codec(name), "{at}");
                    assert_eq!(of["codec"], called, "{at}");
                    assert_eq!(of["container"]["damages"], 0, "{at}");
                    // `au` stops at its unit, which may be before the end
                    if command[0] != "au" {
                        assert_eq!(of["container"]["end"], "clean", "{at}");
                    }
                    steady(&mut stream, &[&raw]);
                    steady(&mut track, &[&of_file, of_pipe]);
                    assert_eq!(track, stream, "{at}");
                }
                let (stream, track) = (ask(&raw, false), ask(file, false));
                assert_eq!(track.status.code(), stream.status.code(), "{at}");
                let lines = |out: &[u8], name: &str| -> Vec<String> {
                    text(out)
                        .lines()
                        .filter(|line| !line.to_ascii_lowercase().starts_with("speed:"))
                        .map(|line| line.replace(name, "THE STREAM"))
                        .collect()
                };
                let called = if file == "-" { of_pipe } else { &of_file };
                assert_eq!(
                    lines(&track.stdout, called),
                    lines(&stream.stdout, &raw),
                    "{at}"
                );
                let heard = lines(&track.stderr, called);
                assert!(
                    heard[0].starts_with("Matroska track 2: "),
                    "{at}: {heard:?}"
                );
                assert_eq!(heard[1..], lines(&stream.stderr, &raw), "{at}");
            }
        }
    }
}

fn deliveries_are_the_same(name: &str, tag: &str, at_least: usize) {
    let dir = Dir::new(tag);
    let mut compared = 0;
    let raw = dir.file(name, &fixture(name));
    let bytes = wrapped(name);
    let film = dir.file("film.bin", &bytes);
    let mut asked = vec![
        vec!["--format", "wav"],
        vec!["--format", "caf", "--report", "REPORT"],
    ];
    if name.starts_with("authored-scene") {
        asked.push(vec!["--format", "damf"]);
        asked.push(vec!["--format", "adm"]);
        asked.push(vec!["--render", "5.1"]);
    }
    if is_ac3(name) {
        asked.push(vec!["--programme", "all"]);
        if name.starts_with("authored-scene") {
            asked.push(vec!["--format", "damf", "--joc-tap", "TAP"]);
        }
    } else {
        asked.push(vec!["-p", "all"]);
        asked.push(vec!["-p", "all", "--report", "REPORT"]);
    }
    for options in asked {
        let decode = |file: &str, into: &str| {
            let into = dir.empty(into);
            // the tap makes its own directory
            let tap = dir.0.join("tap");
            let _ = std::fs::remove_dir_all(&tap);
            let [out, report, tap_name] = [into.join("o.wav"), into.join("report"), tap.clone()]
                .map(|p| p.to_str().unwrap().to_owned());
            let mut args = vec!["decode", file, "-o", &out];
            args.extend(options.iter().map(|o| match *o {
                "REPORT" => &report,
                "TAP" => &tap_name,
                o => o,
            }));
            let ran = if file == "-" {
                piped(&args, &bytes)
            } else {
                run(&args)
            };
            assert_eq!(ran.status.code(), Some(0), "{args:?}: {}", said(&ran));
            let mut made = files(&into);
            if tap.exists() {
                made.extend(files(&tap));
            }
            for (name, bytes) in &mut made {
                if name == "report" {
                    let mut of: Value = serde_json::from_slice(bytes).unwrap();
                    let track = of.as_object_mut().unwrap().remove("track");
                    assert_eq!(track.is_some(), file != raw, "{args:?}");
                    let text = of.to_string().replace("\\\\", "/");
                    let into = into.to_str().unwrap().replace('\\', "/");
                    *bytes = [&film, &raw, "<stdin>"]
                        .iter()
                        .map(|name| name.replace('\\', "/"))
                        .fold(text.replace(&into, "INTO"), |text, name| {
                            text.replace(&name, "THE STREAM")
                        })
                        .replace(" (track 2)", "")
                        .into_bytes();
                }
            }
            made
        };
        let stream = decode(&raw, "raw");
        for file in [&film[..], "-"] {
            let track = decode(file, "track");
            assert!(!track.is_empty());
            let names = |of: &[(String, Vec<u8>)]| -> Vec<String> {
                of.iter().map(|(name, _)| name.clone()).collect()
            };
            assert_eq!(names(&track), names(&stream), "{options:?} of {name}");
            for (a, b) in track.iter().zip(&stream) {
                assert!(a.1 == b.1, "{options:?} of {name}: {} differs", a.0);
                compared += 1;
            }
        }
    }
    assert!(compared >= at_least, "{compared}");
}

#[test]
fn a_delivery_of_an_eac3_track_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[0], "deliveries-eac3", 20);
}

#[test]
fn a_delivery_of_an_ac3_track_is_the_delivery_of_its_stream() {
    deliveries_are_the_same("ac3-20-coupled.ac3", "ac3", 3);
}

#[test]
fn a_delivery_of_an_mlp_track_with_objects_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[1], "deliveries-objects", 20);
}

#[test]
fn a_delivery_of_a_truehd_track_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[2], "deliveries-20", 8);
    deliveries_are_the_same(FIXTURES[3], "deliveries-51", 8);
}

#[test]
fn a_delivery_of_an_mlp_track_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[4], "deliveries-mlp", 8);
}

/// Samples to standard output, and a comparison against them.
#[test]
fn a_track_goes_to_standard_output_and_to_a_comparison() {
    let dir = Dir::new("compare");
    let bytes = wrapped("truehd-20-44k.thd");
    let film = dir.file("film.mkv", &bytes);
    let raw = dir.file("raw.thd", &fixture("truehd-20-44k.thd"));
    let samples = |file: &str| {
        let args = ["decode", file, "-p", "0", "--format", "pcm", "-o", "-"];
        let ran = if file == "-" {
            piped(&args, &bytes)
        } else {
            run(&args)
        };
        assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
        ran.stdout
    };
    let of_stream = samples(&raw);
    assert!(!of_stream.is_empty());
    assert!(samples(&film) == of_stream && samples("-") == of_stream);
    let reference = dir.file("reference.pcm", &of_stream);
    let args = |file| {
        [
            "compare",
            file,
            "-p",
            "0",
            "-r",
            &reference,
            "--reference-format",
            "s24le",
        ]
        .map(str::to_owned)
    };
    for file in [&film[..], "-"] {
        let args = args(file);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let ran = if file == "-" {
            piped(&args, &bytes)
        } else {
            run(&args)
        };
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    }
}

/// Which track is read where several could be, and what is said where none
/// is.
#[test]
fn the_track_is_the_one_asked_for_or_the_only_one_there_can_be() {
    let dir = Dir::new("selection");
    let (first, second) = ("truehd-20-44k.thd", "truehd-51-88k.thd");
    let (a, b) = (fixture(first), fixture(second));
    let block = |number, stream: &[u8]| -> Vec<u8> {
        mkv::frames(stream, true)
            .iter()
            .flat_map(|frame| simple(number, 0, Lacing::None, &[frame]))
            .collect()
    };
    let cluster = mkv::cluster(
        0,
        &[
            block(3, &a),
            block(7, &b),
            simple(9, 0, Lacing::None, &[b"no stream of ours"]),
        ],
    );
    let film = |tag: &str, one: &[u8], two: &[u8], other: &[u8]| {
        let tracks = [
            mkv::track(1, VIDEO, "V_AV1", &[]),
            mkv::track(3, AUDIO, "A_TRUEHD", one),
            mkv::track(7, AUDIO, "A_TRUEHD", two),
            mkv::track(9, AUDIO, "A_DTS", other),
        ];
        dir.file(tag, &mkv::file(&tracks, std::slice::from_ref(&cluster)))
    };
    let rate = |file: &str, more: &[&str]| {
        let ran = run(&[&["info", file, "--json"], more].concat());
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
        parsed(&ran)["track"]["number"].as_u64().unwrap()
    };
    let refused = |args: &[&str]| {
        let ran = run(args);
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        text(&ran.stderr)
    };
    let (yes, no) = (uint(DEFAULT, 1), uint(DEFAULT, 0));
    let one = film("one.mkv", &no, &yes, &yes);
    assert_eq!(rate(&one, &[]), 7);
    assert_eq!(rate(&one, &["--track", "3"]), 3);
    assert_eq!(rate(&one, &["--track", "7"]), 7);
    // two of them, by its own word, by the word of the format, or none
    let named = [&yes[..], &el(NAME, b"Commentary")].concat();
    for (tag, one, two) in [
        ("both.mkv", &named[..], &yes[..]),
        ("unsaid.mkv", &named, &[]),
        ("neither.mkv", &no, &no),
    ] {
        let file = film(tag, one, two, &yes);
        for command in ["info", "verify", "emdf"] {
            let why = refused(&[command, &file]);
            for line in [
                "has more than one track that can be read: name one with --track",
                "\n  --track 3        track 3: TrueHD (A_TRUEHD)",
                "\n  --track 7        track 7: TrueHD (A_TRUEHD)",
                "track 9: audio (A_DTS)",
                "its codec is not TrueHD, AC-3 or E-AC-3",
            ] {
                assert!(why.contains(line), "{line}: {why}");
            }
            assert!(
                !why.contains("track 1"),
                "a video track is no choice: {why}"
            );
        }
        assert_eq!(rate(&file, &["--track", "3"]), 3);
    }
    let why = refused(&["info", &one, "--track", "2"]);
    assert!(
        why.contains("has no track 2") && why.contains("--track 7"),
        "{why}"
    );
    assert!(why.contains("not the id of mkvextract"), "{why}");
    let why = refused(&["info", &one, "--track", "9"]);
    assert!(
        why.contains("track 9 of ") && why.contains("its codec is not"),
        "{why}"
    );
    let why = refused(&["info", &one, "--track", "1"]);
    assert!(why.contains("it is not an audio track"), "{why}");
    let ran = run(&["info", &one, "--track", "0"]);
    assert_eq!(ran.status.code(), Some(2));

    // of what is not Matroska there is no track to name
    let raw = dir.file("raw.thd", &a);
    let why = refused(&["info", &raw, "--track", "1"]);
    assert!(
        why.contains("--track names a track of a Matroska file"),
        "{why}"
    );
    let ran = piped(&["verify", "-", "--track", "1"], &a);
    assert_eq!(ran.status.code(), Some(2));
    assert!(text(&ran.stderr).contains("<stdin> is not one"));
    let why = refused(&["info", &dir.at("absent.mkv"), "--track", "1"]);
    assert!(!why.contains("--track names"), "it is not there: {why}");
    // and the name of a file says nothing
    let named = dir.file("raw.mkv", &a);
    assert_eq!(run(&["info", &named]).status.code(), Some(0));
}

#[test]
fn a_file_without_a_track_to_read_says_why() {
    let dir = Dir::new("none");
    let encodings = |inner: &[u8]| el(mkv::ENCODINGS, &el(mkv::ENCODING, inner));
    let zlib = encodings(&el(0x5034, &uint(0x4254, 0)));
    let encrypted = encodings(&[uint(0x5033, 1), el(0x5035, &[])].concat());
    for (tag, tracks, why) in [
        ("empty", vec![], "It has no audio track."),
        (
            "video",
            vec![mkv::track(1, VIDEO, "V_AV1", &[])],
            "It has no audio track.",
        ),
        (
            "zlib",
            vec![mkv::track(1, AUDIO, "A_TRUEHD", &zlib)],
            "it is compressed (zlib)",
        ),
        (
            "encrypted",
            vec![mkv::track(1, AUDIO, "A_AC3", &encrypted)],
            "it is encrypted",
        ),
        (
            "dts",
            vec![mkv::track(1, AUDIO, "A_DTS", &[])],
            "its codec is not TrueHD",
        ),
    ] {
        let bytes = mkv::file(&tracks, &[mkv::cluster(0, &[])]);
        let film = dir.file(tag, &bytes);
        let out = dir.at("out.wav");
        for args in [vec!["verify", &film], vec!["decode", &film, "-o", &out]] {
            let ran = run(&args);
            assert_eq!(ran.status.code(), Some(2), "{tag}: {}", said(&ran));
            let heard = text(&ran.stderr);
            assert!(
                heard.contains("has no track that can be read"),
                "{tag}: {heard}"
            );
            assert!(heard.contains(why), "{tag}: {heard}");
        }
        let ran = piped(&["info", "-"], &bytes);
        assert_eq!(ran.status.code(), Some(2), "{tag}");
        assert!(text(&ran.stderr).contains(why), "{tag}");
        assert!(!Path::new(&out).exists());
        if tag != "empty" && tag != "video" {
            let ran = run(&["info", &film, "--track", "1"]);
            assert_eq!(ran.status.code(), Some(2), "{tag}");
            assert!(text(&ran.stderr).contains(why), "{tag}");
        }
    }
}

/// The list of the tracks, in which nothing the file calls them reaches the
/// terminal as a control character.
#[test]
fn the_tracks_are_listed_and_their_names_are_harmless() {
    let dir = Dir::new("list");
    let name = "Dub\x1b[2J\r\n\u{9b}31m\u{202e}\u{7f} \"5.1\" ş";
    let extra = [el(NAME, name.as_bytes()), el(0x22_b59c, b"tur\x07")].concat();
    let tracks = [
        mkv::track(1, VIDEO, "V_AV1", &[]),
        mkv::track(4, AUDIO, "A_EAC3", &extra),
    ];
    let stream = fixture("authored-scene.ec3");
    let frames = mkv::frames(&stream, false);
    let cluster = mkv::cluster(0, &[simple(4, 0, Lacing::None, &frames[..1])]);
    let bytes = mkv::file(&tracks, &[cluster]);
    let film = dir.file("film.mkv", &bytes);
    let harmless = |out: &[u8]| {
        let text = text(out);
        let bad = text
            .chars()
            .find(|&c| (c.is_control() && c != '\n') || c == '\u{202e}');
        assert_eq!(bad, None, "{text:?}");
        text
    };
    for of_pipe in [false, true] {
        let ask = |more: &[&str]| {
            let file = if of_pipe { "-" } else { &film };
            let args = [&["info", file, "--tracks"], more].concat();
            let ran = if of_pipe {
                piped(&args, &bytes)
            } else {
                run(&args)
            };
            assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
            ran.stdout
        };
        let list = harmless(&ask(&[]));
        let lines: Vec<&str> = list.lines().collect();
        assert!(lines[0].ends_with(": 2 tracks"), "{list}");
        assert_eq!(
            lines[1],
            "  track 1: video (V_AV1), language eng, default, UID 1001; cannot be read: it is \
             not an audio track"
        );
        assert_eq!(
            lines[2],
            "  track 4: E-AC-3 (A_EAC3), language tur\\u{7}, name \"Dub\\u{1b}[2J\\r\\n\
             \\u{9b}31m\\u{202e}\\u{7f} \\\"5.1\\\" ş\", default, UID 1004; read with --track 4"
        );
        assert_eq!(lines.len(), 3);
        let list: Value = serde_json::from_slice(&ask(&["--json"])).unwrap();
        assert_eq!(list["tracks"][0]["readable"], false);
        assert_eq!(list["tracks"][0]["why_not"], "it is not an audio track");
        assert_eq!(
            list["tracks"][1],
            json!({
                "number": 4, "uid": 1004, "type": "audio", "codec": "E-AC-3",
                "codec_id": "A_EAC3", "language": "tur\u{7}",
                "name": "Dub\x1b[2J\r\n\u{fffd}31m\u{202e}\u{fffd} \"5.1\" ş",
                "default": true, "enabled": true, "readable": true, "why_not": null,
            })
        );
    }
    // a name goes on for as long as it likes in a report and not in a line
    let long = "ş".repeat(121);
    let tracks = [120, 121].map(|len| {
        let name = &long[..len * "ş".len()];
        mkv::track(len as u64, AUDIO, "A_EAC3", &el(NAME, name.as_bytes()))
    });
    let named = dir.file("named.mkv", &mkv::file(&tracks, &[]));
    let list = text(&run(&["info", &named, "--tracks"]).stdout);
    let shown = "ş".repeat(120);
    assert!(list.contains(&format!("name \"{shown}\", ")), "{list}");
    assert!(list.contains(&format!("name \"{shown}...\", ")), "{list}");
    let list = parsed(&run(&["info", &named, "--tracks", "--json"]));
    assert_eq!(list["tracks"][1]["name"], long);

    let ran = run(&["verify", &film]);
    assert!(harmless(&ran.stderr).starts_with("Matroska track 4: E-AC-3 (A_EAC3)"));
    let ran = run(&["info", &film, "--track", "9"]);
    assert_eq!(ran.status.code(), Some(2));
    harmless(&ran.stderr);
    for args in [
        vec!["info", &film, "--tracks", "--track", "4"],
        vec!["info", &film, "--tracks", "--programme", "0"],
        vec!["info", &dir.file("raw.ec3", &stream), "--tracks"],
        vec!["info", &dir.at("absent"), "--tracks"],
    ] {
        assert_eq!(run(&args).status.code(), Some(2), "{args:?}");
    }
}

/// What a run on a file that is cut or damaged came to.
struct Came {
    /// The report of every presentation, or every programme.
    every: Value,
    code: Option<i32>,
    /// The reports of `verify` and of a decode.
    verify: Value,
    decode: Value,
    /// Whether the decode is at its name, and as partial.
    whole: bool,
    partial: bool,
    heard: String,
}

fn come(dir: &Dir, bytes: &[u8], of_pipe: bool) -> Came {
    let film = dir.file("broken.mkv", bytes);
    let film = if of_pipe { "-" } else { &film };
    let ask = |args: &[&str]| {
        if of_pipe {
            piped(args, bytes)
        } else {
            run(args)
        }
    };
    let into = dir.empty("into");
    let out = into.join("o.wav");
    let out = out.to_str().unwrap();
    let verify = ask(&["verify", film, "--json"]);
    let decode = ask(&["decode", film, "-o", out, "--json"]);
    assert_eq!(
        verify.status.code(),
        decode.status.code(),
        "{}",
        said(&decode)
    );
    let plain = dir.empty("plain");
    let plainly = ask(&["decode", film, "-o", plain.join("o.wav").to_str().unwrap()]);
    assert_eq!(
        plainly.status.code(),
        decode.status.code(),
        "{}",
        said(&plainly)
    );
    let names = |dir: &Path| -> Vec<String> { files(dir).into_iter().map(|f| f.0).collect() };
    assert_eq!(names(&plain), names(&into));
    let partial = into.join("o.partial.wav").exists();
    let every = {
        let (all, report) = (dir.empty("all"), dir.at("every.json"));
        let all_of = if bytes.windows(6).any(|w| w == b"A_EAC3") {
            "--programme"
        } else {
            "-p"
        };
        let out = all.join("o.wav");
        let args = ["decode", film, all_of, "all", "-o", out.to_str().unwrap()];
        for reported in [true, false] {
            let args = [
                &args[..],
                &["--report", &report][..if reported { 2 } else { 0 }],
            ]
            .concat();
            let ran = ask(&args);
            assert_eq!(ran.status.code(), decode.status.code(), "{}", said(&ran));
            let made = names(&all);
            assert!(!made.is_empty() && made.iter().all(|n| n.contains(".partial") == partial));
            dir.empty("all");
        }
        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap()
    };
    if !of_pipe {
        // `info` fails for the file and not for the stream
        let file = &parsed(&verify)["track"]["container"];
        let info = i32::from(file["end"] != "clean" || file["damages"] != 0) * 7;
        let code = decode.status.code();
        for (command, code) in [("info", Some(info)), ("emdf", code), ("oamd", code)] {
            let ran = ask(&[command, film]);
            assert_eq!(ran.status.code(), code, "{command}: {}", said(&ran));
        }
    }
    Came {
        code: decode.status.code(),
        verify: parsed(&verify),
        decode: parsed(&decode),
        whole: Path::new(out).exists(),
        partial,
        every,
        heard: text(&decode.stderr),
    }
}

/// A file cut anywhere leaves a part of the programme, and says so: inside a
/// cluster, inside the header of a block, inside a frame, and inside the
/// index, where every frame is there and nothing says that no more follow.
#[test]
fn a_file_that_is_cut_leaves_a_partial_output() {
    let dir = Dir::new("cut");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let whole = wrapped(name);
        let stream = fixture(name);
        let index = whole.len() - 303;
        let last = clusters(name, &stream);
        let last = index - last.last().unwrap().len();
        // the blocks of the last cluster, and its last block of the track
        let marks: Vec<usize> = (last..index - 4).filter(|&at| whole[at] == 0xa3).collect();
        assert!(!marks.is_empty());
        let block = {
            let frames = mkv::frames(&stream, !is_ac3(name));
            let left = (frames.len() - 1) % 3 + 1;
            let frames = &frames[frames.len() - left..];
            let lacing = if left > 1 { Lacing::Ebml } else { Lacing::None };
            // the number of a block in its cluster does not change its length
            simple(2, 0, lacing, frames).len()
        };
        for (what, at) in [
            ("a cluster", index - block),
            ("a block header", index - block + 5),
            ("a frame", index - 9),
            ("the index", index + 100),
        ] {
            for of_pipe in [false, true] {
                let at_all = format!("{name} cut inside {what}, from a pipe: {of_pipe}");
                let came = come(&dir, &whole[..at], of_pipe);
                assert_eq!(came.code, Some(7), "{at_all}: {}", came.heard);
                assert!(came.partial && !came.whole, "{at_all}");
                assert_eq!(came.decode["delivery"]["status"], "partial", "{at_all}");
                assert_eq!(came.decode["delivery"]["reason"], "input_cut", "{at_all}");
                assert_eq!(came.decode["exit_code"], 7, "{at_all}");
                assert_eq!(came.decode["verdict"], "faulty", "{at_all}");
                assert_eq!(came.verify["clean"], false, "{at_all}");
                for report in [&came.verify, &came.decode] {
                    let file = &report["track"]["container"];
                    assert_eq!(file["end"], "cut", "{at_all}");
                    assert_eq!(file["cut_at"], at, "{at_all}");
                    assert_eq!(file["damages"], 0, "{at_all}");
                }
                let words = "1 cut in the Matroska file, where the track ends";
                assert!(
                    came.heard.contains("the Matroska input is cut"),
                    "{}",
                    came.heard
                );
                let findings = came.decode["findings"].as_array().unwrap();
                assert!(findings.contains(&json!(words)), "{at_all}: {findings:?}");
            }
        }
    }
}

/// An index after the last cluster is no cut end of the track, and a frame
/// that lacks its end is one although the file is whole.
#[test]
fn the_end_that_counts_is_that_of_the_track() {
    let dir = Dir::new("end");
    let name = "truehd-20-44k.thd";
    for of_pipe in [false, true] {
        let came = come(&dir, &wrapped(name), of_pipe);
        assert_eq!(came.code, Some(0), "{}", came.heard);
        assert!(came.whole && !came.partial);
        assert_eq!(came.decode["delivery"]["status"], "complete");

        let stream = fixture(name);
        let frames = mkv::frames(&stream, true);
        let (last, before) = frames.split_last().unwrap();
        let mut blocks: Vec<Vec<u8>> = before
            .iter()
            .map(|frame| simple(2, 0, Lacing::None, &[frame]))
            .collect();
        blocks.push(simple(2, 0, Lacing::None, &[&last[..last.len() - 6]]));
        let parts = [mkv::cluster(0, &blocks), el(CUES, &[7; 300])];
        let came = come(&dir, &mkv::file(&tracks(name), &parts), of_pipe);
        assert_eq!(came.decode["track"]["container"]["end"], "clean");
        assert_eq!(came.decode["delivery"]["reason"], "input_cut");
        assert!(came.partial && !came.whole);
    }
}

/// A block of the track that breaks the format, with sizes of frames that do
/// not add up.
fn damaged_block() -> Vec<u8> {
    let block = [&mkv::vint(2, 1)[..], &[0, 0, 0x04, 1], &[1, 2, 3]].concat();
    el(SIMPLE_BLOCK, &block)
}

/// Damage is read past, counted once however often the file is read, and
/// fails the run.
#[test]
fn a_damaged_block_is_read_past_and_said() {
    let dir = Dir::new("damage");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let mut parts = clusters(name, &fixture(name));
        let bad = mkv::cluster(8, &[damaged_block()]);
        parts.insert(1, bad.clone());
        parts.push(bad);
        let bytes = mkv::file(&tracks(name), &parts);
        let mut places: Vec<usize> = bytes
            .windows(damaged_block().len())
            .enumerate()
            .filter(|(_, window)| **window == *damaged_block())
            .map(|(at, _)| at)
            .collect();
        places.dedup();
        assert_eq!(places.len(), 2);
        for of_pipe in [false, true] {
            let came = come(&dir, &bytes, of_pipe);
            assert_eq!(came.code, Some(7), "{}", came.heard);
            // the frames are all there, and the file says more were
            assert!(came.whole && !came.partial, "{name}");
            assert_eq!(came.decode["delivery"]["status"], "damaged");
            assert_eq!(came.decode["delivery"]["length"]["exact"], false);
            assert_eq!(came.verify["clean"], false);
            for report in [&came.verify, &came.decode] {
                let file = &report["track"]["container"];
                assert_eq!(file["end"], "clean", "{name}");
                assert_eq!(file["damages"], 2, "{name}");
                let told: Vec<usize> = file["damaged_at"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|place| place["offset"].as_u64().unwrap() as usize)
                    .collect();
                assert_eq!(told, places, "{name}");
            }
            assert!(
                came.heard
                    .contains(&format!("damaged at byte {}", places[0]))
            );
            let words = json!(["2 damaged places in the Matroska file"]);
            assert_eq!(came.decode["findings"], words);
            assert_eq!(came.every["track"], came.decode["track"]);
            let key = if is_ac3(name) {
                "programmes"
            } else {
                "presentations"
            };
            for member in came.every[key].as_array().unwrap() {
                assert_eq!(
                    (&member["findings"], &member["exit_code"]),
                    (&words, &json!(7))
                );
            }
        }
    }
}

/// Damage before the first frame leaves nothing to deliver.
#[test]
fn damage_before_any_sound_is_an_error() {
    let dir = Dir::new("silent");
    let name = "truehd-20-44k.thd";
    let nothing = [mkv::cluster(0, &[damaged_block()])];
    let whole = wrapped(name);
    let cut_in_the_first = {
        let head = mkv::file(&tracks(name), &[]).len();
        // the ids and sizes of the segment and the cluster take a few more
        whole[..head + 30].to_vec()
    };
    let mut other = whole.clone();
    let at = other.windows(8).position(|w| w == b"matroska").unwrap();
    other[at] = b'n';
    for (what, bytes, why) in [
        (
            "damage alone",
            mkv::file(&tracks(name), &nothing),
            "do not add up",
        ),
        ("a cut in the first block", cut_in_the_first, "is cut"),
        ("a cut in the head", whole[..60].to_vec(), "is cut"),
        ("another kind of file", other, "another kind of reader"),
        ("a header alone", whole[..4].to_vec(), "Matroska"),
    ] {
        let film = dir.file("silent.mkv", &bytes);
        let out = dir.at("o.wav");
        for of_pipe in [false, true] {
            let file = if of_pipe { "-" } else { &film };
            for args in [
                vec!["verify", file],
                vec!["info", file],
                vec!["decode", file, "-o", &out],
                vec!["decode", file, "-o", &out, "--format", "damf"],
            ] {
                let ran = if of_pipe {
                    piped(&args, &bytes)
                } else {
                    run(&args)
                };
                let heard = text(&ran.stderr);
                assert_eq!(ran.status.code(), Some(2), "{what}, {args:?}: {heard}");
                assert!(heard.contains(why), "{what}, {args:?}: {heard}");
            }
        }
        assert_eq!(files(&dir.0).len(), 1, "{what} left a file");
    }
}

/// What may hide damage and is none by itself is a warning.
#[test]
fn what_the_reader_passes_over_is_a_warning() {
    let dir = Dir::new("warnings");
    let name = "truehd-20-44k.thd";
    let mut parts = clusters(name, &fixture(name));
    parts.push(mkv::cluster(
        9,
        &[
            el(0x4d99, b"unknown"),
            simple(5, 0, Lacing::None, &[b"stray"]),
        ],
    ));
    let mut bytes = mkv::file(&tracks(name), &parts);
    let end = bytes.len();
    bytes.extend(b"another file");
    for of_pipe in [false, true] {
        let came = come(&dir, &bytes, of_pipe);
        assert_eq!(came.code, Some(0), "{}", came.heard);
        assert!(came.whole && !came.partial);
        let file = &came.decode["track"]["container"];
        assert_eq!(file["unknown_elements"], 1);
        assert_eq!(file["stray_blocks"], 1);
        assert_eq!(file["data_after_segment"], end);
        assert_eq!(came.heard.matches("warning: ").count(), 3, "{}", came.heard);
    }
}

/// `Tracks` after the clusters is found in a file and cannot be in a pipe.
#[test]
fn tracks_at_the_end_are_read_of_a_file_and_not_of_a_pipe() {
    let dir = Dir::new("late");
    let name = "truehd-20-44k.thd";
    let clusters = clusters(name, &fixture(name)).concat();
    let tracks = el(mkv::TRACKS, &tracks(name).concat());
    let info = mkv::info(1_000_000);
    let seek = |at: u64| {
        let seek = [
            el(0x53ab, &0x1654_ae6bu32.to_be_bytes()),
            el_sized(0x53ac, 8, &at.to_be_bytes()),
        ];
        el(mkv::SEEK_HEAD, &el(0x4dbb, &seek.concat()))
    };
    let at = (seek(0).len() + info.len() + clusters.len()) as u64;
    let body = [seek(at), info, clusters, tracks].concat();
    let bytes = [mkv::ebml(), el(mkv::SEGMENT, &body)].concat();
    let film = dir.file("late.mkv", &bytes);
    let out = dir.at("o.wav");
    for args in [
        vec!["info", &film],
        vec!["info", &film, "--tracks"],
        vec!["decode", &film, "-o", &out],
    ] {
        let ran = run(&args);
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    }
    for args in [
        vec!["info", "-"],
        vec!["info", "-", "--tracks"],
        vec!["decode", "-", "-o", &out],
        vec!["compare", "-", "-r", &out],
    ] {
        let ran = piped(&args, &bytes);
        assert_eq!(ran.status.code(), Some(2), "{}", said(&ran));
        assert!(
            text(&ran.stderr).contains("give the file by its name"),
            "{}",
            said(&ran)
        );
    }
}

/// The file is what an output may not take the place of, whatever track of it
/// is read.
#[test]
fn the_file_of_a_track_is_not_written_over() {
    let dir = Dir::new("guard");
    let bytes = wrapped("authored-scene.mlp");
    let film = dir.file("film.wav", &bytes);
    for more in [&["--json"][..], &[], &["--render", "5.1"], &["-p", "all"]] {
        let args = [&["decode", &film, "-o", &film], more].concat();
        let ran = run(&args);
        assert!(
            std::fs::read(&film).unwrap() == bytes,
            "{args:?} wrote over it"
        );
        if more != ["-p", "all"] {
            assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        }
    }
    let ran = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-", "-o", &film])
        .stdin(std::fs::File::open(&film).unwrap())
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(2), "{}", said(&ran));
    assert!(std::fs::read(&film).unwrap() == bytes);
}

/// A command that cannot do its work on a track says so, and does nothing.
#[test]
fn a_command_that_reads_no_matroska_refuses_it() {
    let dir = Dir::new("refusals");
    let film = dir.file("film.mkv", &wrapped("authored-scene.ec3"));
    let out = dir.at("out");
    for (args, why) in [
        (vec!["thd-demux", &film, "-o", &out], "one stream"),
        (vec!["repair", &film, "-o", &out], "does not write Matroska"),
        (
            vec!["eac3-ecpl-inject", &film, "-o", &out],
            "does not write Matroska",
        ),
        (
            vec!["eac3-joc-config", &film, "-o", &out, "--dmx-config", "0"],
            "does not write Matroska",
        ),
        (
            vec![
                "eac3-joc-offset",
                &film,
                "-o",
                &out,
                "--offset-ts-bits",
                "3",
            ],
            "does not write Matroska",
        ),
        (
            vec!["eac3-fields", &film, "--json"],
            "not that place in the Matroska file",
        ),
        (
            vec!["master-check", &film],
            "takes a finished master, the .atmos file of a DAMF set or an ADM BWF file",
        ),
    ] {
        let ran = run(&args);
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        let heard = text(&ran.stderr);
        assert!(
            heard.contains("is a Matroska file, which this command does not read"),
            "{heard}"
        );
        assert!(heard.contains(why), "{heard}");
        let ran = run(&[&args[..], &["--track", "2"]].concat());
        assert_eq!(ran.status.code(), Some(2), "{args:?}");
        assert!(
            text(&ran.stderr).contains("--track does not apply"),
            "{}",
            said(&ran)
        );
    }
    let ran = run(&["rules", "--track", "2"]);
    assert_eq!(ran.status.code(), Some(2));
    assert_eq!(files(&dir.0).len(), 1);
}

/// `eac3-fields` refuses the file on a pipe in the words it refuses it by its
/// name in, before a track of it is looked for, and reads a raw stream there.
#[test]
fn a_command_that_reads_no_matroska_refuses_it_from_a_pipe() {
    let dir = Dir::new("refused-pipe");
    let stream = fixture("authored-scene.ec3");
    let whole = wrapped("authored-scene.ec3");
    let two = {
        let mut tracks = tracks("authored-scene.ec3");
        tracks.push(mkv::track(3, AUDIO, "A_EAC3", &[]));
        mkv::file(&tracks, &clusters("authored-scene.ec3", &stream))
    };
    let film = dir.file("film.mkv", &whole);
    let by_name = parsed(&run(&["eac3-fields", &film, "--json"]))["error"]
        .as_str()
        .unwrap()
        .replace(&film, "<stdin>");
    for bytes in [&whole[..], &whole[..whole.len() - 20], &whole[..8], &two] {
        let ran = piped(&["eac3-fields", "-", "--json"], bytes);
        assert_eq!(ran.status.code(), Some(2), "{}", said(&ran));
        assert_eq!(parsed(&ran)["error"], by_name);
        assert!(!text(&ran.stderr).contains("Matroska track"));
    }
    let raw = dir.file("raw.ec3", &stream);
    let (of_file, of_pipe) = (
        run(&["eac3-fields", &raw, "--json"]),
        piped(&["eac3-fields", "-", "--json"], &stream),
    );
    assert_eq!(of_pipe.status.code(), Some(0), "{}", said(&of_pipe));
    assert!(of_pipe.stdout == of_file.stdout);
}

/// A stream of which no frame decodes has no report, and one broken file more
/// around it makes no text of the document that says so.
#[test]
fn what_is_asked_for_as_json_is_json_whatever_the_file_is() {
    let dir = Dir::new("json");
    let name = "authored-scene.ec3";
    let mut stream = Vec::new();
    for frame in &mkv::frames(&fixture(name), false)[..6] {
        stream.extend(&frame[..8]);
        stream.resize(stream.len() + frame.len() - 8, 0xff);
    }
    let whole = mkv::file(&tracks(name), &clusters(name, &stream));
    let raw = dir.file("bad.ec3", &stream);
    for (bytes, code) in [(&whole[..], None), (&whole[..whole.len() - 30], Some(7))] {
        let film = dir.file("bad.mkv", bytes);
        for command in ["info", "verify", "emdf", "oamd"] {
            let of_raw = run(&[command, &raw, "--json"]);
            for file in [&film, "-"] {
                let args = [command, file, "--json"];
                let ran = if file == "-" {
                    piped(&args, bytes)
                } else {
                    run(&args)
                };
                let code = code.or(of_raw.status.code());
                assert_eq!(ran.status.code(), code, "{args:?}: {}", said(&ran));
                assert_eq!(
                    parsed(&ran).get("error"),
                    parsed(&of_raw).get("error"),
                    "{args:?}"
                );
            }
        }
        let of_raw = run(&["info", &raw, "--json"]);
        assert_eq!(
            parsed(&of_raw)["error"],
            "there is nothing to report of the stream"
        );
    }
}

/// Damage that nothing says where to go on behind ends the track, as a cut
/// does.
#[test]
fn damage_that_is_not_read_past_ends_the_track() {
    let dir = Dir::new("ends");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let stream = fixture(name);
        let frames = mkv::frames(&stream, !is_ac3(name));
        let sound: Vec<u8> = frames
            .iter()
            .flat_map(|frame| simple(2, 0, Lacing::None, &[frame]))
            .collect();
        // a cluster of unknown size, and in it an element of unknown size
        let open = [uint(TIMESTAMP, 0), sound, el_unknown(VOID, &[])].concat();
        let bytes = mkv::file(&tracks(name), &[el_unknown(CLUSTER, &open)]);
        let place = bytes.len() - el_unknown(VOID, &[]).len();
        for of_pipe in [false, true] {
            let came = come(&dir, &bytes, of_pipe);
            assert_eq!(came.code, Some(7), "{}", came.heard);
            assert!(came.partial && !came.whole, "{name}");
            for report in [&came.verify, &came.decode] {
                let file = &report["track"]["container"];
                assert_eq!(file["end"], "damaged", "{name}");
                assert_eq!(file["cut_at"], Value::Null, "{name}");
                assert_eq!(file["damages"], 1, "{name}");
                assert_eq!(file["damaged_at"][0]["offset"], place, "{name}");
                assert_eq!(file["damaged_at"].as_array().unwrap().len(), 1, "{name}");
            }
            let words = "1 damaged place in the Matroska file that is not read past, where the \
                         track ends";
            let findings = came.decode["findings"].as_array().unwrap();
            assert!(findings.contains(&json!(words)), "{findings:?}");
        }
    }
}

/// What cannot be opened or read says why, whether a track is asked for or
/// not: it was not found to be no Matroska file.
#[test]
fn a_file_that_cannot_be_opened_says_why() {
    let dir = Dir::new("closed");
    let folder = dir.empty("folder").to_str().unwrap().to_owned();
    let held = dir.file("held.mkv", &wrapped("authored-scene.ec3"));
    #[cfg(windows)]
    let _held = {
        use std::os::windows::fs::OpenOptionsExt as _;
        let mut alone = std::fs::OpenOptions::new();
        alone.read(true).share_mode(0).open(&held).unwrap()
    };
    let mut closed = vec![folder, dir.at("absent")];
    closed.extend(cfg!(windows).then_some(held));
    let out = dir.at("o.wav");
    for file in &closed {
        for args in [
            vec!["info", file],
            vec!["verify", file],
            vec!["oamd", file],
            vec!["decode", file, "-o", &out],
            vec!["decode", file, "-o", &out, "--format", "damf"],
        ] {
            let why = |ran: &Output| {
                assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(ran));
                let heard = text(&ran.stderr);
                assert!(heard.contains("(os error "), "{args:?}: {heard}");
                assert!(!heard.contains("is not one"), "{args:?}: {heard}");
                heard
            };
            let plain = why(&run(&args));
            let asked = why(&run(&[&args[..], &["--track", "2"]].concat()));
            assert_eq!(asked, plain, "{args:?}");
        }
    }
}

/// A pipe that has a name is read as the one that has none.
#[cfg(unix)]
#[test]
fn a_named_pipe_is_read_as_a_pipe() {
    let name = "authored-scene.ec3";
    let (raw, film) = (fixture(name), wrapped(name));
    let pipe = "/dev/stdin";
    for command in ["info", "verify", "emdf", "oamd"] {
        for bytes in [&raw, &film] {
            let [of_name, of_dash] = [pipe, "-"].map(|file| {
                let ran = piped(&[command, file, "--json"], bytes);
                assert_eq!(ran.status.code(), Some(0), "{command}: {}", said(&ran));
                let mut report = parsed(&ran);
                let names = ["/dev/stdin", "<stdin>"];
                steady(&mut report, &names);
                steady(
                    &mut report,
                    &names
                        .map(|name| format!("{name} (track 2)"))
                        .each_ref()
                        .map(|n| &**n),
                );
                report
            });
            assert_eq!(of_name, of_dash, "{command}");
        }
    }
    let ran = piped(&["eac3-fields", pipe, "--json"], &film);
    assert_eq!(ran.status.code(), Some(2), "{}", said(&ran));
    assert!(said(&ran).contains("which this command does not read"));
    let ran = piped(&["eac3-fields", pipe, "--json"], &raw);
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
}

/// An object output and a render fail with the file as the samples do, with
/// a report and without.
#[test]
fn an_object_output_of_a_broken_file_fails() {
    let dir = Dir::new("objects");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let mut parts = clusters(name, &fixture(name));
        let cut = {
            let whole = mkv::file(&tracks(name), &parts);
            whole[..whole.len() - 9].to_vec()
        };
        parts.push(mkv::cluster(8, &[damaged_block()]));
        let damaged = mkv::file(&tracks(name), &parts);
        for (bytes, partial, words) in [
            (cut, true, "1 cut in the Matroska file"),
            (damaged, false, "1 damaged place"),
        ] {
            let film = dir.file("film.mkv", &bytes);
            for form in [
                ["--format", "damf"],
                ["--format", "adm"],
                ["--render", "5.1"],
            ] {
                for report in [false, true] {
                    let out = dir.empty("out");
                    let to = out.join("o.wav");
                    let report_to = dir.at("report.json");
                    let mut args = vec!["decode", &film, "-o", to.to_str().unwrap()];
                    args.extend(form);
                    if report {
                        args.extend(["--report", &report_to]);
                    }
                    let ran = run(&args);
                    let heard = text(&ran.stderr);
                    assert_eq!(ran.status.code(), Some(7), "{args:?}: {heard}");
                    assert_eq!(heard.matches(words).count(), 1, "{args:?}: {heard}");
                    assert!(!heard.lines().any(|line| line == "done"), "{args:?}");
                    let made = files(&out);
                    assert!(!made.is_empty());
                    assert!(made.iter().all(|(n, _)| n.contains(".partial") == partial));
                    if report {
                        let told: Value =
                            serde_json::from_slice(&std::fs::read(&report_to).unwrap()).unwrap();
                        assert_eq!(told["exit_code"], 7, "{args:?}");
                        assert_eq!(told["verdict"], "faulty", "{args:?}");
                        let found = told["findings"].to_string();
                        assert_eq!(found.matches(words).count(), 1, "{args:?}: {found}");
                        let status = if partial { "partial" } else { "damaged" };
                        assert_eq!(told["delivery"]["status"], status, "{args:?}");
                        let end = if partial { "cut" } else { "clean" };
                        assert_eq!(told["track"]["container"]["end"], end, "{args:?}");
                    }
                }
            }
        }
    }
}

/// Whatever a command says of a broken file says that it is broken: the text
/// of a report, the log of events, and what the log says of the delivery.
#[test]
fn every_word_on_a_broken_file_says_so() {
    let dir = Dir::new("words");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let sound = wrapped(name);
        let cut_in_the_index = sound[..sound.len() - 50].to_vec();
        // the stream has a fault of its own there, and the file still is told
        let cut_in_a_frame = sound[..sound.len() - 303 - 9].to_vec();
        let mut parts = clusters(name, &fixture(name));
        parts.push(mkv::cluster(8, &[damaged_block()]));
        let damaged = mkv::file(&tracks(name), &parts);
        let sound = dir.file("sound.mkv", &sound);
        for (bytes, status, words) in [
            (
                cut_in_the_index,
                "partial",
                "1 cut in the Matroska file, where the track ends",
            ),
            (
                cut_in_a_frame,
                "partial",
                "1 cut in the Matroska file, where the track ends",
            ),
            (damaged, "damaged", "1 damaged places in the Matroska file"),
        ] {
            let film = dir.file("film.mkv", &bytes);
            for command in ["info", "verify", "emdf", "oamd"] {
                let words = format!("\nMatroska file:     {words}\n");
                let whole = text(&run(&[command, &sound]).stdout);
                assert!(!whole.contains("Matroska file:"), "{command}: {whole}");
                let ran = run(&[command, &film]);
                let told = text(&ran.stdout);
                assert_eq!(ran.status.code(), Some(7), "{command}");
                assert!(told.contains(&words), "{command}: {told}");
                if command != "info" {
                    assert!(whole.ends_with("Result:            CLEAN\n"), "{whole}");
                    let word = match command {
                        "verify" if !is_ac3(name) => "NON-CONFORMANT",
                        _ => "PROBLEMS",
                    };
                    assert!(
                        told.ends_with(&format!("Result:            {word}\n")),
                        "{told}"
                    );
                    assert_eq!(told.matches("Result:").count(), 1, "{told}");
                }
            }
            let all = if is_ac3(name) { "--programme" } else { "-p" };
            for form in [
                &["--format", "wav"][..],
                &["--format", "wav", "--sample-format", "s32"],
                &[all, "all"],
                &["--format", "damf"],
                &["--render", "5.1"],
            ] {
                for report in [false, true] {
                    let out = dir.empty("out").join("o.wav");
                    let (events, report_to) = (dir.at("events"), dir.at("report"));
                    let _ = std::fs::remove_file(&events);
                    let mut args = vec!["decode", &film, "-o", out.to_str().unwrap()];
                    args.extend(form);
                    args.extend(["--events", &events]);
                    if report {
                        args.extend(["--report", &report_to]);
                    }
                    let ran = run(&args);
                    assert_eq!(ran.status.code(), Some(7), "{args:?}: {}", said(&ran));
                    let events: Vec<Value> = std::fs::read_to_string(&events)
                        .unwrap()
                        .lines()
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect();
                    let told = events.iter().filter(|e| e["message"] == words).count();
                    assert_eq!(told, 1, "{args:?}: {events:?}");
                    let end = events.last().unwrap();
                    assert_eq!(end["exit_code"], 7, "{args:?}");
                    assert_eq!(end["delivery"]["status"], status, "{args:?}: {end}");
                    assert_eq!(end["delivery"]["length"]["exact"], false, "{args:?}: {end}");
                }
            }
        }
    }
}

/// The report of a decode is what its schema says, whatever the reason that
/// the timestamps were not held against the sound; and then it has none of
/// what they would have come to.
#[test]
fn a_report_says_nothing_of_timestamps_it_could_not_measure() {
    let dir = Dir::new("timestamps");
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/decode-report.schema.json"
    ))
    .unwrap();
    let name = "authored-scene.mlp";
    let stream = fixture(name);
    let units = &frames(name, &stream)[..400];
    let timed: Vec<(u64, &[u8])> = units
        .iter()
        .enumerate()
        .map(|(k, unit)| (heard_at(name, k) + if k < 5 { 0 } else { 20 }, *unit))
        .collect();
    // the unit `at` in blocks of a byte, behind a block that is in no unit
    let split = |at: usize| {
        let mut blocks = timed.clone();
        let (ms, unit) = blocks.remove(at);
        let bytes = unit[..40].chunks(1).chain([&unit[40..]]);
        let bytes = [&[0; 10][..]].into_iter().chain(bytes);
        blocks.splice(at..at, bytes.map(|of| (ms, of)));
        blocks
    };
    let in_step = |bytes: &'static [u8]| (0..).zip(bytes.chunks(1001));
    let shifted: &'static [u8] = stream[1..60_000].to_vec().leak();
    let synced = (20..).find(|&k| units[k][4..7] == [0xf8, 0x72, 0x6f]);
    let e_ac3 = fixture("authored-scene.ec3");
    let e_ac3 = frames("authored-scene.ec3", &e_ac3).into_iter().enumerate();
    let e_ac3 = e_ac3.map(|(k, frame)| (k as u64 * 32 + if k < 5 { 0 } else { 20 }, frame));
    let one = [(0, units[0])].into_iter().chain(in_step(shifted));
    type Blocks<'a> = Vec<(u64, &'a [u8])>;
    let cases: [(&str, Blocks, Option<&str>); 7] = [
        ("A_TRUEHD", timed.clone(), None),
        (
            "untimed",
            timed.clone(),
            Some("no block with a timestamp was"),
        ),
        ("A_EAC3", e_ac3.collect(), None),
        (
            "A_TRUEHD",
            in_step(shifted).collect(),
            Some("fewer than two blocks"),
        ),
        ("A_TRUEHD", one.collect(), Some("fewer than two blocks")),
        ("A_TRUEHD", split(0), Some("more blocks than can wait")),
        (
            "A_TRUEHD",
            split(synced.unwrap()),
            Some("more blocks than can wait"),
        ),
    ];
    for (k, (codec, blocks, why)) in cases.into_iter().enumerate() {
        let clusters: Vec<Vec<u8>> = blocks
            .iter()
            .map(|(ms, bytes)| {
                let block = simple(2, 0, Lacing::None, &[*bytes]);
                if codec == "untimed" {
                    el(CLUSTER, &block)
                } else {
                    mkv::cluster(*ms, &[block])
                }
            })
            .collect();
        let codec = codec.replace("untimed", "A_TRUEHD");
        let film = mkv::file(&[mkv::track(2, AUDIO, &codec, &[])], &clusters);
        let (film, report) = (dir.file("film.mkv", &film), dir.at(&format!("{k}.json")));
        let out = run(&[
            "decode", &film, "--format", "pcm", "-o", "-", "--report", &report,
        ]);
        let report = std::fs::read(&report).unwrap_or_else(|e| panic!("{k}: {e} {}", said(&out)));
        let report: Value = serde_json::from_slice(&report).unwrap();
        let mut errors = Vec::new();
        schema::validate(&schema, &schema, &report, "$", &mut errors);
        assert!(errors.is_empty(), "{k}: {errors:#?}");
        let of = &report["track"]["container"]["timestamps"];
        match why {
            None => assert_eq!((&of["why_not"], &of["gaps"]), (&Value::Null, &json!(1))),
            Some(why) => {
                assert!(of["why_not"].as_str().unwrap().starts_with(why), "{of:#}");
                let of_none = json!([0, 0, 0, 0, 0, [], null, null, false]);
                let of = [
                    "gaps",
                    "gaps_ns",
                    "overlaps",
                    "overlaps_ns",
                    "stray_timestamps",
                    "steps",
                    "sound_ns",
                    "drift_ns",
                    "drifts",
                ]
                .map(|name| of[name].clone());
                assert_eq!(json!(of), of_none, "{k}");
            }
        }
    }
}
