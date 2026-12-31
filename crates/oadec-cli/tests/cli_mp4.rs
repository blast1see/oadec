//! A track of an MP4 file is the stream it holds.
//!
//! Every command that reads a track of a Matroska file reads one of an MP4
//! file as well, from the file and from a pipe: what it reports and delivers
//! of the track is what it does of the stream by itself. What differs is said
//! here too: which track is read, and what a file that is cut or damaged
//! comes to.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

#[path = "../../oadec-engine/tests/support/mp4_film.rs"]
mod mp4_film;
#[path = "support/schema.rs"]
mod schema;
use mp4_film::mp4::{self, Trak, bx, full, hdlr, sized, sound as entry, stsd, tkhd};
use mp4_film::{NORMAL, edits, film, film_listed_last, head, listed, missized, parts, sound};

/// Runs `oadec`, with `bytes` on its standard input through a pipe where one
/// of `args` is `-` for it.
fn run(args: &[&str], bytes: &[u8]) -> Output {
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

fn parsed(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(out)))
}

fn json_at(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// A directory of a test, removed when the test has passed.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oadec-mp4-{tag}-{}", std::process::id()));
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

/// The files of a directory, by name.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let entries = std::fs::read_dir(dir).unwrap().map(Result::unwrap);
    let mut files: Vec<_> = entries
        .map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect();
    files.sort();
    files
}

fn fixture(name: &str) -> Vec<u8> {
    let of = |dir| Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    std::fs::read(of("tests/fixtures"))
        .or_else(|_| std::fs::read(of("../oadec-eac3/tests/fixtures")))
        .unwrap()
}

fn film_of(name: &str) -> Vec<u8> {
    film(&sound(name, &fixture(name)))
}

fn is_ac3(name: &str) -> bool {
    name.ends_with("c3")
}

const FIXTURES: [&str; 6] = [
    "authored-scene.ec3",
    "authored-scene.mlp",
    "truehd-20-44k.thd",
    "truehd-51-88k.thd",
    "mlp-51-96k.mlp",
    "ac3-20-coupled.ac3",
];

/// A report without what the clock put in it and what it calls its stream.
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

#[test]
fn r21_p5_a_report_of_a_track_is_the_report_of_its_stream() {
    let dir = Dir::new("reports");
    for name in FIXTURES {
        let raw = dir.file(name, &fixture(name));
        let bytes = film_of(name);
        let film = dir.file("film.bin", &bytes);
        let of_file = format!("{film} (track 2)");
        let names = [&raw[..], &of_file, "<stdin> (track 2)"];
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
        let (codec, codec_id) = match name.rsplit_once('.').unwrap().1 {
            "ac3" => ("AC-3", "ac-3"),
            "ec3" => ("E-AC-3", "ec-3"),
            _ => ("TrueHD", "mlpa"),
        };
        for command in commands {
            let at = format!("{command:?} of {name}");
            let ask =
                |file: &str, more: &[&str]| run(&[&command[..], &[file], more].concat(), &bytes);
            let lines = |out: &[u8]| -> Vec<String> {
                let text = names
                    .iter()
                    .fold(text(out), |text, name| text.replace(name, "THE STREAM"));
                let timed = |line: &&str| !line.to_ascii_lowercase().starts_with("speed:");
                text.lines().filter(timed).map(str::to_owned).collect()
            };
            let stream = ask(&raw, &[]);
            // `au` reads what comes in as TrueHD, whatever it is
            let of_pipe = !(command[0] == "au" && is_ac3(name));
            for file in [&film[..], "-"].into_iter().take(1 + usize::from(of_pipe)) {
                let track = ask(file, &[]);
                assert_eq!(track.status.code(), stream.status.code(), "{at}");
                assert_eq!(lines(&track.stdout), lines(&stream.stdout), "{at}");
                let heard = lines(&track.stderr);
                let which =
                    format!("MP4 track 2: {codec} ({codec_id}), language eng, name \"Sound\"");
                assert_eq!(heard[0], which, "{at}");
                assert_eq!(heard[1..], lines(&stream.stderr), "{at}");
                if command[0] == "eac3-blocks" {
                    continue;
                }
                let (stream, track) = (ask(&raw, &["--json"]), ask(file, &["--json"]));
                assert_eq!(track.status.code(), stream.status.code(), "{at}");
                let (mut stream, mut track) = (parsed(&stream), parsed(&track));
                let of = track.as_object_mut().unwrap().remove("track").expect(&at);
                assert_eq!(of["number"], 2, "{at}");
                assert_eq!(of["codec"], codec, "{at}");
                assert_eq!(of["container"]["format"], "MP4", "{at}");
                assert_eq!(of["container"]["damages"], 0, "{at}");
                // `au` stops at its unit, which may be before the end
                if command[0] != "au" {
                    assert_eq!(of["container"]["end"], "clean", "{at}");
                }
                steady(&mut stream, &names);
                steady(&mut track, &names);
                assert_eq!(track, stream, "{at}");
            }
        }
    }
}

/// Every delivery of the stream `name`, from the file and from a pipe, is
/// that of its stream, file by file, its report too but for the track.
fn deliveries_are_the_same(name: &str, at_least: usize) {
    let dir = Dir::new(&format!("deliveries-{name}"));
    let raw = dir.file(name, &fixture(name));
    let bytes = film_of(name);
    let film = dir.file("film.bin", &bytes);
    let mut asked = vec![
        vec!["--format", "wav"],
        vec!["--format", "caf", "--report", "REPORT"],
        vec![if is_ac3(name) { "--programme" } else { "-p" }, "all"],
        vec![
            if is_ac3(name) { "--programme" } else { "-p" },
            "all",
            "--report",
            "REPORT",
        ],
    ];
    if name.starts_with("authored-scene") {
        asked.push(vec!["--format", "damf", "--report", "REPORT"]);
        asked.push(vec!["--format", "adm"]);
        asked.push(vec!["--render", "5.1"]);
        if is_ac3(name) {
            asked.push(vec!["--format", "damf", "--joc-tap", "TAP"]);
        }
    }
    let mut compared = 0;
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
            let ran = run(&args, &bytes);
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
                    let slashes = |s: &str| s.replace("\\\\", "/").replace('\\', "/");
                    *bytes = [into.to_str().unwrap(), &film, &raw, "<stdin>"]
                        .iter()
                        .fold(slashes(&of.to_string()), |text, name| {
                            text.replace(&slashes(name), "THE STREAM")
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
fn r21_p5_a_delivery_of_an_eac3_track_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[0], 24);
}

#[test]
fn r21_p5_a_delivery_of_a_track_with_objects_is_the_delivery_of_its_stream() {
    deliveries_are_the_same(FIXTURES[1], 24);
}

#[test]
fn r21_p5_a_delivery_of_a_track_of_channels_is_the_delivery_of_its_stream() {
    for name in &FIXTURES[2..] {
        deliveries_are_the_same(name, 8);
    }
}

/// Samples to standard output, and a comparison against them.
#[test]
fn r21_p5_a_track_goes_to_standard_output_and_to_a_comparison() {
    let dir = Dir::new("compare");
    let name = "truehd-20-44k.thd";
    let bytes = film_of(name);
    let film = dir.file("film.mp4", &bytes);
    let raw = dir.file("raw.thd", &fixture(name));
    let samples = |file: &str| {
        let args = ["decode", file, "-p", "0", "--format", "pcm", "-o", "-"];
        let ran = run(&args, &bytes);
        assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
        ran.stdout
    };
    let of_stream = samples(&raw);
    assert!(!of_stream.is_empty());
    assert!(samples(&film) == of_stream && samples("-") == of_stream);
    let reference = dir.file("reference.pcm", &of_stream);
    let form = ["-p", "0", "--reference-format", "s24le", "-r", &reference];
    for file in [&film[..], "-"] {
        let ran = run(&[&["compare", file][..], &form].concat(), &bytes);
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    }
}

/// Two TrueHD tracks and one of another codec, each enabled or not.
fn three(enabled: [bool; 3]) -> Vec<u8> {
    let (mut traks, mut media) = listed(
        &sound("truehd-20-44k.thd", &fixture("truehd-20-44k.thd")),
        3,
        0,
    );
    let (more, behind) = listed(
        &sound("truehd-51-88k.thd", &fixture("truehd-51-88k.thd")),
        3,
        0,
    );
    let base = media.len() as u64;
    traks.remove(0);
    traks.push(more[1].clone());
    traks[1].offsets.iter_mut().for_each(|at| *at += base);
    media.extend(behind);
    traks.push(Trak::new(9, b"dtsc", &[], 1));
    for ((trak, id), enabled) in traks.iter_mut().zip([3, 7, 9]).zip(enabled) {
        trak.tkhd = tkhd(id);
        trak.tkhd[11] = if enabled { 7 } else { 6 };
    }
    let mut picture = Trak::new(1, b"avc1", &[], 1);
    picture.tkhd = tkhd(1);
    traks.insert(0, picture);
    mp4::first(&traks, &[], &media)
}

/// Which track is read where several could be, and what is said where none
/// is.
#[test]
fn r21_p5_the_track_is_the_one_asked_for_or_the_only_one_there_can_be() {
    let dir = Dir::new("selection");
    let number = |file: &str, more: &[&str]| {
        let ran = run(&[&["info", file, "--json"], more].concat(), &[]);
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
        parsed(&ran)["track"]["number"].as_u64().unwrap()
    };
    let refused = |args: &[&str]| {
        let ran = run(args, &[]);
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        text(&ran.stderr)
    };
    let one = dir.file("one.mp4", &three([false, true, true]));
    assert_eq!(number(&one, &[]), 7);
    assert_eq!(number(&one, &["--track", "3"]), 3);
    for (name, enabled) in [("both", true), ("neither", false)] {
        let file = dir.file(name, &three([enabled, enabled, true]));
        for command in ["info", "verify", "emdf"] {
            let why = refused(&[command, &file]);
            for line in [
                "has more than one track that can be read: name one with --track",
                "\n  --track 3        track 3: TrueHD (mlpa)",
                "\n  --track 7        track 7: TrueHD (mlpa)",
                "track 9: audio (dtsc)",
                "its codec is not TrueHD, AC-3 or E-AC-3",
            ] {
                assert!(why.contains(line), "{line}: {why}");
            }
            assert!(!why.contains("track 1"), "a picture is no choice: {why}");
            assert_eq!(why.contains(", not enabled"), !enabled, "{why}");
        }
        assert_eq!(number(&file, &["--track", "3"]), 3);
    }
    let why = refused(&["info", &one, "--track", "2"]);
    assert!(
        why.contains("has no track 2; --track takes the track_ID."),
        "{why}"
    );
    let why = refused(&["info", &one, "--track", "9"]);
    assert!(why.contains("cannot be read: its codec is not"), "{why}");
    let why = refused(&["info", &one, "--track", "1"]);
    assert!(why.contains("it is not an audio track"), "{why}");

    // of what has no tracks there is none to name, and none to list
    let raw = dir.file("raw.mp4", &fixture("truehd-20-44k.thd"));
    let why = refused(&["info", &raw, "--track", "1"]);
    let words = "--track names a track of a Matroska file or an MP4 file";
    assert!(why.contains(words), "{why}");
    let why = refused(&["info", &raw, "--tracks"]);
    assert!(
        why.contains("of a Matroska file or an MP4 file, and "),
        "{why}"
    );
    // and the name of a file says nothing
    let ran = run(&["info", &raw], &[]);
    assert_eq!(ran.status.code(), Some(0));
    assert!(!text(&ran.stderr).contains("track"));
    let named = dir.file("film.mkv", &film_of("authored-scene.ec3"));
    assert_eq!(number(&named, &[]), 2);
}

#[test]
fn r21_p5_the_tracks_are_listed_and_their_names_are_harmless() {
    let dir = Dir::new("list");
    let name = "authored-scene.ec3";
    let (mut traks, media) = listed(&sound(name, &fixture(name)), 3, 700);
    let called = "Dub\x1b[2J\u{202e} \"5.1\"";
    traks[1].hdlr = hdlr(b"soun", &[called.as_bytes(), &[0]].concat());
    traks[1].in_mdia = full(b"elng", 0, 0, b"tur\x07\0");
    let bytes = mp4::first(&traks, &[], &media);
    let film = dir.file("film.mp4", &bytes);
    for file in [&film[..], "-"] {
        let ran = run(&["info", file, "--tracks"], &bytes);
        assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
        let list = text(&ran.stdout);
        let lines: Vec<&str> = list.lines().collect();
        assert!(lines[0].ends_with(": 2 tracks"), "{list}");
        assert_eq!(
            lines[1..],
            [
                "  track 1: video (avc1), language eng, name \"Sound\"; cannot be read: it is \
                 not an audio track",
                "  track 2: E-AC-3 (ec-3), language tur\\u{7}, name \"Dub\\u{1b}[2J\\u{202e} \
                 \\\"5.1\\\"\"; read with --track 2",
            ]
        );
        let list = parsed(&run(&["info", file, "--tracks", "--json"], &bytes));
        assert_eq!(list["tracks"][0]["readable"], false);
        assert_eq!(
            list["tracks"][1],
            json!({
                "number": 2, "uid": null, "type": "audio", "codec": "E-AC-3",
                "codec_id": "ec-3", "language": "tur\u{7}", "name": called,
                "default": null, "enabled": true, "readable": true, "why_not": null,
            })
        );
    }
}

#[test]
fn r21_p5_a_file_without_a_track_to_read_says_why() {
    let dir = Dir::new("none");
    let name = "authored-scene.ec3";
    let (mut traks, media) = listed(&sound(name, &fixture(name)), 3, 700);
    traks[1].stsd = stsd(&[bx(b"enca", &entry(0, 1, &bx(b"sinf", &[0; 8])))]);
    let encrypted = mp4::first(&traks, &[], &media);
    let picture = mp4::first(&traks[..1], &[], &media);
    let mut other = [traks[1].clone()];
    other[0].stsd = stsd(&[bx(b"mp4a", &entry(0, 1, &[]))]);
    let other = mp4::first(&other, &[], &media);
    let empty = mp4::first(&[], &[], &[]);
    let out = dir.at("out.wav");
    for (what, bytes, why) in [
        ("encrypted", encrypted, "it is encrypted"),
        ("a picture", picture, "It has no audio track."),
        ("another codec", other, "its codec is not TrueHD"),
        ("nothing", empty, "It has no audio track."),
    ] {
        let film = dir.file("none.mp4", &bytes);
        for file in [&film[..], "-"] {
            for args in [vec!["verify", file], vec!["decode", file, "-o", &out]] {
                let ran = run(&args, &bytes);
                let heard = text(&ran.stderr);
                assert_eq!(ran.status.code(), Some(2), "{what}: {heard}");
                assert!(heard.contains("has no track that can be read"), "{heard}");
                assert!(heard.contains(why), "{what}: {heard}");
            }
        }
        assert_eq!(files(&dir.0).len(), 1, "{what} left a file");
    }
}

/// What a run on a file that is cut or damaged came to: the reports of
/// `verify`, of a decode and of one of every programme or presentation.
struct Came {
    verify: Value,
    decode: Value,
    every: Value,
    heard: String,
}

/// Runs the commands over `bytes`, whose exit code is to be `code` and whose
/// output is to be `partial` or has its name.
fn come(dir: &Dir, bytes: &[u8], file: &str, code: i32, partial: bool) -> Came {
    let into = dir.empty("into");
    let ask = |args: &[&str]| {
        let ran = run(args, bytes);
        assert_eq!(ran.status.code(), Some(code), "{args:?}: {}", said(&ran));
        ran
    };
    let made = |dir: &Path| {
        let names: Vec<String> = files(dir).into_iter().map(|f| f.0).collect();
        let is = |name: &String| name.contains(".partial.") == partial;
        assert!(!names.is_empty() && names.iter().all(is), "{names:?}");
    };
    let out = into.join("o.wav");
    let out = out.to_str().unwrap();
    let verify = ask(&["verify", file, "--json"]);
    let decode = ask(&["decode", file, "-o", out, "--json"]);
    made(&into);
    dir.empty("into");
    ask(&["decode", file, "-o", out]);
    made(&into);
    dir.empty("into");
    let all = if parsed(&verify)["track"]["codec"] == "TrueHD" {
        "-p"
    } else {
        "--programme"
    };
    let report = dir.at("every.json");
    ask(&["decode", file, all, "all", "-o", out, "--report", &report]);
    made(&into);
    for command in ["info", "emdf", "oamd"] {
        ask(&[command, file]);
    }
    Came {
        verify: parsed(&verify),
        decode: parsed(&decode),
        every: json_at(&report),
        heard: text(&decode.stderr),
    }
}

/// How often `words` are among the findings of a report.
fn times(report: &Value, words: &str) -> usize {
    let findings = report["findings"].as_array().unwrap();
    findings.iter().filter(|of| **of == words).count()
}

/// A file cut in the sound leaves a part of the programme, and says so.
#[test]
fn r21_p5_a_file_that_is_cut_leaves_a_partial_output() {
    let dir = Dir::new("cut");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let of = sound(name, &fixture(name));
        let last = of.samples.last().unwrap().len();
        let tables = film(&of);
        let fragments = [head(&of), parts(&of, 5).concat()].concat();
        for (what, bytes) in [
            ("in a sample", &tables[..tables.len() - 9]),
            ("before a sample", &tables[..tables.len() - last]),
            ("in a fragment", &fragments[..fragments.len() - 9]),
        ] {
            let film = dir.file("cut.mp4", bytes);
            for file in [&film[..], "-"] {
                let at = format!("{name} cut {what}, {file}");
                let came = come(&dir, bytes, file, 7, true);
                assert_eq!(came.decode["delivery"]["status"], "partial", "{at}");
                assert_eq!(came.decode["delivery"]["reason"], "input_cut", "{at}");
                assert_eq!(came.decode["exit_code"], 7, "{at}");
                assert_eq!(came.decode["verdict"], "faulty", "{at}");
                assert_eq!(came.verify["clean"], false, "{at}");
                for report in [&came.verify, &came.decode, &came.every] {
                    let file = &report["track"]["container"];
                    assert_eq!(file["end"], "cut", "{at}");
                    assert_eq!(file["cut_at"], bytes.len(), "{at}");
                    assert_eq!(file["damages"], 0, "{at}");
                }
                assert!(came.heard.contains("the MP4 input is cut"), "{at}");
                let words = "1 cut in the MP4 file, where the track ends";
                assert_eq!(times(&came.decode, words), 1, "{at}");
            }
        }
    }
}

/// A sample that is not what its size says is told and given out, and the
/// track goes on.
#[test]
fn r21_p5_a_sample_of_another_size_is_read_past_and_said() {
    let dir = Dir::new("damage");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let of = missized(&sound(name, &fixture(name)), 7);
        let bytes = film(&of);
        let place = |sample: &[u8]| bytes.windows(sample.len()).position(|w| w == sample);
        let film = dir.file("damaged.mp4", &bytes);
        for file in [&film[..], "-"] {
            let came = come(&dir, &bytes, file, 7, false);
            assert_eq!(came.decode["delivery"]["status"], "damaged");
            assert_eq!(came.verify["clean"], false);
            for report in [&came.verify, &came.decode, &came.every] {
                let file = &report["track"]["container"];
                assert_eq!(file["end"], "clean", "{name}");
                assert_eq!(file["damages"], 2, "{name}");
                let offset = file["damaged_at"][0]["offset"].as_u64().unwrap();
                assert_eq!(Some(offset as usize), place(&of.samples[7]), "{name}");
            }
            let words = json!(["2 damaged places in the MP4 file"]);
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

/// Damage that nothing says where to go on behind ends the track, as a cut
/// does.
#[test]
fn r21_p5_damage_that_is_not_read_past_ends_the_track() {
    let dir = Dir::new("ends");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        let of = sound(name, &fixture(name));
        let parts = parts(&of, 5);
        let (last, before) = parts.split_last().unwrap();
        let bad = sized(b"free", 3, &[0; 40]);
        let before = [head(&of), before.concat()].concat();
        let bytes = [&before[..], &bad, last].concat();
        let film = dir.file("ends.mp4", &bytes);
        for file in [&film[..], "-"] {
            let came = come(&dir, &bytes, file, 7, true);
            for report in [&came.verify, &came.decode, &came.every] {
                let file = &report["track"]["container"];
                assert_eq!(file["end"], "damaged", "{name}");
                assert_eq!(file["cut_at"], Value::Null, "{name}");
                assert_eq!(file["damages"], 1, "{name}");
                let place = json!([{
                    "offset": before.len(),
                    "fault": "a box size that is not valid",
                }]);
                assert_eq!(file["damaged_at"], place, "{name}");
            }
            let words = "1 damaged place in the MP4 file that is not read past, where the track \
                         ends";
            assert_eq!(times(&came.decode, words), 1, "{name}");
        }
    }
}

/// Behind a track whose tables have said that it is whole, a fault of the
/// file fails the run and takes nothing from the output.
#[test]
fn r21_p5_a_fault_behind_the_track_leaves_the_output_whole() {
    let dir = Dir::new("behind");
    for name in ["truehd-20-44k.thd", "authored-scene.ec3"] {
        for (bad, what) in [
            (sized(b"free", 3, &[0; 40]), "damaged place"),
            (sized(b"free", 999, &[0; 40]), "cut"),
        ] {
            let bytes = [film_of(name), bad].concat();
            let film = dir.file("behind.mp4", &bytes);
            for file in [&film[..], "-"] {
                let came = come(&dir, &bytes, file, 7, false);
                let cut = what == "cut";
                for report in [&came.verify, &came.decode, &came.every] {
                    let file = &report["track"]["container"];
                    assert_eq!(file["end"], "clean", "{name}");
                    assert_eq!(file["cut_at"].is_u64(), cut, "{name}");
                    assert_eq!(file["damages"], u64::from(!cut), "{name}");
                }
                let words = json!([format!("1 {what} in the MP4 file, behind the track")]);
                assert_eq!(came.decode["findings"], words, "{name}");
                assert_eq!(came.decode["delivery"]["status"], "damaged", "{name}");
                assert_eq!(came.verify["clean"], false);
            }
        }
    }
}

/// Before the first frame there is nothing to deliver.
#[test]
fn r21_p5_a_fault_before_any_sound_is_an_error() {
    let dir = Dir::new("silent");
    let name = "truehd-20-44k.thd";
    let of = sound(name, &fixture(name));
    let whole = film(&of);
    let (traks, media) = listed(&of, 3, 0);
    let mut cut = mp4::first(&traks[1..], &[], &media);
    cut.truncate(cut.len() - media.len());
    let version = {
        let mut whole = whole.clone();
        let at = whole.windows(4).position(|w| w == b"mvhd").unwrap();
        whole[at + 4] = 2;
        whole
    };
    let edit = {
        let (mut traks, media) = listed(&of, 3, 700);
        traks[1].edts = bx(b"edts", &full(b"elst", 2, 0, &[0; 4]));
        mp4::first(&traks, &[], &media)
    };
    let cases = [
        (
            "damage alone",
            [head(&of), sized(b"free", 3, &[0; 40])].concat(),
            "a box size that is not valid",
        ),
        ("no sample at all", cut, "is cut"),
        ("a cut in the head", whole[..90].to_vec(), "is cut"),
        (
            "a box of another version",
            version,
            "of a version that is not known",
        ),
        (
            "an edit list of one",
            edit,
            "of a version that is not known",
        ),
    ];
    for (k, (what, bytes, why)) in cases.into_iter().enumerate() {
        // a name of its own: the file before may still be looked at
        let film = dir.file(&format!("silent-{k}.mp4"), &bytes);
        let out = dir.at("o.wav");
        for file in [&film[..], "-"] {
            for args in [
                vec!["verify", file],
                vec!["info", file],
                vec!["decode", file, "-o", &out],
                vec!["decode", file, "-o", &out, "--format", "damf"],
            ] {
                let ran = run(&args, &bytes);
                let heard = said(&ran);
                let status = ran.status;
                assert_eq!(
                    status.code(),
                    Some(2),
                    "{what}, {args:?}: {status}: {heard}"
                );
                assert!(heard.contains(why), "{what}, {args:?}: {heard}");
            }
        }
        let left: Vec<String> = files(&dir.0).into_iter().map(|(name, _)| name).collect();
        assert_eq!(left.len(), k + 1, "{what} left a file: {left:?}");
    }
}

/// The list of the tracks behind the media data is found in a file and cannot
/// be in a pipe.
#[test]
fn r21_p5_tracks_at_the_end_are_read_of_a_file_and_not_of_a_pipe() {
    let dir = Dir::new("late");
    let name = "truehd-20-44k.thd";
    let bytes = film_listed_last(&sound(name, &fixture(name)));
    let film = dir.file("late.mp4", &bytes);
    let out = dir.at("o.wav");
    for (file, code) in [(&film[..], 0), ("-", 2)] {
        for args in [
            vec!["info", file],
            vec!["info", file, "--tracks"],
            vec!["decode", file, "-o", &out],
        ] {
            let ran = run(&args, &bytes);
            assert_eq!(ran.status.code(), Some(code), "{args:?}: {}", said(&ran));
            let named = text(&ran.stderr).contains("give the file by its name");
            assert_eq!(named, code == 2, "{}", said(&ran));
        }
    }
}

/// What may hide damage and what the file does to the sound is said, is in
/// the report, and is no fault. The report is what its schema says.
#[test]
fn r21_p5_warnings_and_the_edit_list_are_in_the_report() {
    let dir = Dir::new("warnings");
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/decode-report.schema.json"
    ))
    .unwrap();
    let not_applied = "the edit list of the track is not applied, and ";
    let puts_off = "every sample is given: a player puts the sound off by 0.500000 s";
    let warned = "it does more than move the sound once";
    let once: &[[i32; 3]] = &[[500, -1, NORMAL], [0, 0, NORMAL]];
    let twice: &[[i32; 3]] = &[[100, 0, NORMAL], [100, 0, NORMAL]];
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        for (list, says, first) in [(once, puts_off, Some(0.5)), (twice, warned, None)] {
            let (mut traks, media) = listed(&sound(name, &fixture(name)), 3, 700);
            traks[1].edts = edits(list);
            let film = mp4::first(&traks, &[], &media);
            let bytes = [film, bx(b"mo\0f", &[0; 40])].concat();
            let film = dir.file("film.mp4", &bytes);
            for file in [&film[..], "-"] {
                let came = come(&dir, &bytes, file, 0, false);
                let lines = |words: &str| came.heard.matches(words).count();
                assert_eq!(lines("warning: 1 boxes of a type"), 1, "{}", came.heard);
                assert_eq!(lines(not_applied), 1, "{}", came.heard);
                assert_eq!(lines(says), 1, "{}", came.heard);
                assert_eq!(came.decode["findings"], json!([]));
                for report in [&came.decode, &came.every] {
                    let mut errors = Vec::new();
                    schema::validate(&schema, &schema, report, "$", &mut errors);
                    assert!(errors.is_empty(), "{name}: {errors:#?}");
                    let file = &report["track"]["container"];
                    assert_eq!(file["unknown_boxes"], 1, "{name}");
                    assert_eq!(file["edits"]["count"], 2, "{name}");
                    let start = file["timestamps"]["first_ns"].as_f64();
                    assert_eq!(start.map(|ns| ns / 1e9), first, "{name}");
                }
            }
        }
    }
}

/// The file is what an output may not take the place of, whatever track of it
/// is read.
#[test]
fn r21_p5_the_file_of_a_track_is_not_written_over() {
    let dir = Dir::new("guard");
    let bytes = film_of("authored-scene.mlp");
    let film = dir.file("film.wav", &bytes);
    for more in [&["--json"][..], &[], &["--render", "5.1"]] {
        let args = [&["decode", &film, "-o", &film], more].concat();
        let ran = run(&args, &[]);
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        assert!(std::fs::read(&film).unwrap() == bytes, "{args:?}");
    }
}

/// A command that cannot do its work on a track says so, and does nothing.
#[test]
fn r21_p5_a_command_that_reads_no_track_refuses_the_file() {
    let dir = Dir::new("refusals");
    let bytes = film_of("authored-scene.ec3");
    let film = dir.file("film.mp4", &bytes);
    let out = dir.at("out");
    let rewrites = "does not write Matroska or MP4";
    for (args, why) in [
        (vec!["thd-demux", &film, "-o", &out], "one stream"),
        (vec!["repair", &film, "-o", &out], rewrites),
        (vec!["eac3-ecpl-inject", &film, "-o", &out], rewrites),
        (
            vec!["eac3-joc-config", &film, "-o", &out, "--dmx-config", "0"],
            rewrites,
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
            rewrites,
        ),
        (vec!["eac3-fields", &film, "--json"], "a place in a track"),
        (vec!["eac3-fields", "-", "--json"], "a place in a track"),
        (vec!["master-check", &film], "takes a finished master"),
    ] {
        let ran = run(&args, &bytes);
        let heard = text(&ran.stderr);
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
        let words = "is an MP4 file, which this command does not read: ";
        assert!(heard.contains(words) && heard.contains(why), "{heard}");
        let ran = run(&[&args[..], &["--track", "2"]].concat(), &bytes);
        assert_eq!(ran.status.code(), Some(2), "{args:?}");
        assert!(text(&ran.stderr).contains("--track does not apply"));
    }
    assert_eq!(files(&dir.0).len(), 1);
}

/// Whatever a command says of a broken file says that it is broken, once: the
/// text of a report, its document, the log of events, and what the log says of
/// the delivery.
#[test]
fn r21_p5_every_word_on_a_broken_file_says_so_once() {
    let dir = Dir::new("words");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let of = sound(name, &fixture(name));
        let whole = film(&of);
        let behind = [&whole[..], &sized(b"free", 3, &[0; 40])].concat();
        for (bytes, status, words) in [
            (
                &whole[..whole.len() - 9],
                "partial",
                "1 cut in the MP4 file, where the track ends",
            ),
            (
                &film(&missized(&of, 7)),
                "damaged",
                "2 damaged places in the MP4 file",
            ),
            (
                &behind,
                "damaged",
                "1 damaged place in the MP4 file, behind the track",
            ),
        ] {
            let film = dir.file("film.mp4", bytes);
            for command in ["info", "verify", "emdf", "oamd"] {
                let ran = run(&[command, &film], &[]);
                let told = text(&ran.stdout);
                assert_eq!(ran.status.code(), Some(7), "{command}: {told}");
                let line = format!("\nMP4 file:          {words}\n");
                assert_eq!(told.matches(&line).count(), 1, "{command}: {told}");
                assert_eq!(told.matches(words).count(), 1, "{command}: {told}");
                assert!(!told.contains("CLEAN"), "{command}: {told}");
                let report = parsed(&run(&[command, &film, "--json"], &[]));
                assert_eq!(report["track"]["container"]["format"], "MP4", "{command}");
            }
            let all = if is_ac3(name) { "--programme" } else { "-p" };
            for form in [
                &["--format", "wav"][..],
                &["--format", "wav", "--sample-format", "s32"],
                &[all, "all"],
                &["--format", "damf"],
                &["--format", "adm"],
                &["--render", "5.1"],
            ] {
                let out = dir.empty("out").join("o.wav");
                let (events, report) = (dir.at("events"), dir.at("report"));
                let args = [
                    &["decode", &film, "-o", out.to_str().unwrap()],
                    form,
                    &["--events", &events],
                ]
                .concat();
                for reported in [false, true] {
                    let _ = std::fs::remove_file(&events);
                    dir.empty("out");
                    let more = ["--report", &report];
                    let args = [&args[..], &more[..2 * usize::from(reported)]].concat();
                    let ran = run(&args, &[]);
                    let heard = text(&ran.stderr);
                    assert_eq!(ran.status.code(), Some(7), "{args:?}: {heard}");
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
                    if !reported {
                        continue;
                    }
                    let told = json_at(&report);
                    let members = [&told["programmes"], &told["presentations"]];
                    let members = members.iter().find_map(|of| of.as_array());
                    let one = std::slice::from_ref(&told);
                    for report in members.map_or(one, Vec::as_slice) {
                        assert_eq!(times(report, words), 1, "{args:?}: {report}");
                    }
                }
            }
        }
    }
}
