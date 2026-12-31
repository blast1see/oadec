//! The parts of an E-AC-3 programme that has objects for a part of its time
//! only, on the command line: a set for each under `--on-layout-change split`,
//! and the channels beside them in a render. A file, a pipe and a track of a
//! Matroska file give the same.
//!
//! The streams are frames of fixtures laid end to end: those of the authored
//! scene have objects on a 5.1 core, the others are channels alone.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
#[path = "support/schema.rs"]
mod schema;

const REPORT: &str = include_str!("../../../docs/schemas/decode-report.schema.json");
const EVENTS: &str = include_str!("../../../docs/schemas/events.schema.json");
const LOSSES: &str = include_str!("../../../docs/schemas/loss-report.schema.json");

/// What a stream read as it arrives is searched for its first objects.
const HELD: usize = 64 << 20;

/// A directory of a test, removed when the test has passed.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oadec-parts-{tag}-{}", std::process::id()));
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
    fn empty(&self, name: &str) -> Self {
        let dir = self.0.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// Its files, by name.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let entries = std::fs::read_dir(&self.0).unwrap().map(Result::unwrap);
        let mut files: Vec<_> = entries
            .map(|entry| {
                let name = entry.file_name().into_string().unwrap();
                (name, std::fs::read(entry.path()).unwrap())
            })
            .collect();
        files.sort();
        files
    }

    fn names(&self) -> Vec<String> {
        self.files().into_iter().map(|(name, _)| name).collect()
    }

    fn remove(self) {
        std::fs::remove_dir_all(self.0).unwrap();
    }
}

fn check_schema(document: &str, value: &Value) {
    let root: Value = serde_json::from_str(document).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {value}");
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `oadec` with `args`, and `bytes` on standard input where there are any.
fn oadec(args: &[&str], bytes: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        // a run that refuses its stream does not read it to the end
        scope.spawn(move || drop(stdin.write_all(bytes.unwrap_or_default())));
        child.wait_with_output().unwrap()
    })
}

fn fixture(name: &str) -> Vec<u8> {
    let of = |dir| Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    std::fs::read(of("tests/fixtures"))
        .or_else(|_| std::fs::read(of("../oadec-eac3/tests/fixtures")))
        .unwrap()
}

/// The frames of `stream`, of AC-3 and of E-AC-3.
fn frames(stream: &[u8]) -> Vec<&[u8]> {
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

/// `n` frames of the scene from frame `from` on.
fn scene(from: usize, n: usize) -> Vec<u8> {
    let scene = fixture("authored-scene.ec3");
    frames(&scene)[from..from + n].concat()
}

/// `n` frames of channels alone.
fn plain(name: &str, n: usize) -> Vec<u8> {
    let stream = fixture(name);
    frames(&stream)
        .into_iter()
        .cycle()
        .take(n)
        .collect::<Vec<_>>()
        .concat()
}

const FIVE: &str = "eac3-51-hybrid-coupled.ec3";

/// Channels, objects, channels and objects.
fn parts() -> Vec<u8> {
    [plain(FIVE, 3), scene(0, 8), plain(FIVE, 5), scene(8, 6)].concat()
}

/// The frames of `stream` as the audio track of a file, a block each, and each
/// behind a picture of `video` bytes.
fn film(stream: &[u8], video: usize) -> Vec<u8> {
    let tracks = [
        mkv::track(1, mkv::VIDEO, "V_MPEGH/ISO/HEVC", &[]),
        mkv::track(2, mkv::AUDIO, "A_EAC3", &[]),
    ];
    let picture = vec![0x5A; video];
    let clusters: Vec<Vec<u8>> = frames(stream)
        .iter()
        .scan(0, |heard, frame| {
            // a dependent frame sounds with the one before it
            let header = oadec_eac3::FrameHeader::parse(frame).unwrap();
            *heard += u64::from(header.stream_type != oadec_eac3::StreamType::Dependent);
            Some((*heard - 1, frame))
        })
        .map(|(k, frame)| {
            let blocks = [
                mkv::simple(1, 0, mkv::Lacing::None, &[&picture]),
                mkv::simple(2, 0, mkv::Lacing::None, &[frame]),
            ];
            mkv::cluster(32 * k, &blocks)
        })
        .collect();
    mkv::file(&tracks, &clusters)
}

/// What is said of a run, without what the clock put in it and the line that
/// names the track.
fn said(out: &Output) -> Vec<String> {
    let of = text(&out.stderr);
    of.lines()
        .filter(|line| !line.starts_with("core: ") && !line.contains("track 2"))
        .map(str::to_owned)
        .collect()
}

/// Decodes `stream` with `args` from a file, from a pipe and as a track of a
/// Matroska file from both, each to `out` in a directory of its own. All give
/// the same files, words and exit code; the first run and its directory.
fn every_way(dir: &Dir, stream: &[u8], args: &[&str], out: &str) -> (Output, Dir) {
    let track = film(stream, 100);
    let (raw, wrapped) = (dir.file("in.ec3", stream), dir.file("in.mkv", &track));
    let run = |way: &str, input: &str, bytes: Option<&[u8]>| {
        let into = dir.empty(way);
        let output = into.at(out);
        let ran = oadec(&[&["decode", input, "-o", &output], args].concat(), bytes);
        (ran, into)
    };
    let (first, made) = run("file", &raw, None);
    let own = |out: &Output, into: &Dir| -> Vec<String> {
        let words = said(out).into_iter();
        words.map(|line| line.replace(&into.at(""), "")).collect()
    };
    for (way, input, bytes) in [
        ("pipe", "-", Some(stream)),
        ("track", &wrapped, None),
        ("track-pipe", "-", Some(&track)),
    ] {
        let (ran, into) = run(way, input, bytes);
        let at = format!("{way} {args:?}: {}", text(&ran.stderr));
        assert_eq!(ran.status.code(), first.status.code(), "{at}");
        assert_eq!(into.names(), made.names(), "{at}");
        for (a, b) in into.files().iter().zip(&made.files()) {
            assert!(a.1 == b.1, "{} differs: {at}", a.0);
        }
        assert_eq!(own(&ran, &into), own(&first, &made), "{at}");
    }
    (first, made)
}

/// The metadata a decode of `stream` alone writes.
fn metadata_alone(dir: &Dir, stream: &[u8]) -> Vec<u8> {
    let input = dir.file("alone.ec3", stream);
    let into = dir.empty("alone");
    let out = into.at("o");
    let ran = oadec(&["decode", &input, "--format", "damf", "-o", &out], None);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    std::fs::read(into.at("o.atmos.metadata")).unwrap()
}

/// Every part with objects is a set, and the run exits 0; without the option
/// the one output ends where the objects end.
#[test]
fn r20_p7_a_set_for_every_part_with_objects() {
    let dir = Dir::new("sets");
    let split = ["--on-layout-change", "split"];
    let stream = parts();
    for (args, names) in [
        (
            &["--format", "damf"][..],
            &[
                "o.002.atmos",
                "o.002.atmos.audio",
                "o.002.atmos.metadata",
                "o.atmos",
                "o.atmos.audio",
                "o.atmos.metadata",
            ][..],
        ),
        (
            &["--format", "damf", "--metadata-only"],
            &[
                "o.002.atmos",
                "o.002.atmos.metadata",
                "o.atmos",
                "o.atmos.metadata",
            ],
        ),
        (&["--format", "adm"], &["o.002.wav", "o.wav"]),
    ] {
        let (ran, made) = every_way(&dir, &stream, &[args, &split].concat(), "o");
        let words = text(&ran.stderr);
        assert_eq!(ran.status.code(), Some(0), "{words}");
        assert_eq!(made.names(), names);
        assert!(words.contains("split at frame group 11 (byte "), "{words}");
        assert!(words.contains("the set begins at frame group 16 (byte "));
        assert!(words.contains("8 frame groups of channels alone are in no set"));
        if args[1] == "damf" {
            for (name, own) in [
                ("o.atmos.metadata", scene(0, 8)),
                ("o.002.atmos.metadata", scene(8, 6)),
            ] {
                let set = std::fs::read(made.at(name)).unwrap();
                assert!(set == metadata_alone(&dir, &own), "{name}");
            }
        }
    }
    let (ran, made) = every_way(&dir, &stream, &["--format", "damf"], "o");
    assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
    let partial = ["", ".audio", ".metadata"].map(|ext| format!("o.partial.atmos{ext}"));
    assert_eq!(made.names(), partial);
    dir.remove();
}

/// The report, its file, the log of events and the loss reports say which sets
/// there are and where each begins.
#[test]
fn r20_p7_the_reports_have_every_set() {
    let dir = Dir::new("reports");
    let stream = parts();
    let input = dir.file("in.ec3", &stream);
    let wrapped = dir.file("in.mkv", &film(&stream, 100));
    let into = dir.empty("out");
    let [out, report, log, losses] = ["o", "r.json", "log.jsonl", "l.json"].map(|n| into.at(n));
    let begins = |group: usize| {
        let frames = frames(&stream);
        json!({"unit": group, "byte": frames[..group].concat().len(), "sample": group * 1536})
    };
    for (file, bytes) in [
        (&input[..], None),
        ("-", Some(&stream[..])),
        (&wrapped, None),
    ] {
        let ran = oadec(
            &[
                "decode",
                file,
                "--format",
                "damf",
                "--on-layout-change",
                "split",
                "--json",
                "--report",
                &report,
                "--events",
                &log,
                "--loss-report",
                &losses,
                "-o",
                &out,
            ],
            bytes,
        );
        assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
        let of: Value = serde_json::from_slice(&ran.stdout).unwrap();
        check_schema(REPORT, &of);
        let written: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        assert_eq!(written, of);
        assert_eq!(
            (&of["exit_code"], &of["verdict"]),
            (&json!(0), &json!("clean"))
        );
        assert_eq!(of.get("track").is_some(), file == wrapped);
        let files: Vec<String> = ["", ".002"]
            .iter()
            .flat_map(|k| {
                ["", ".audio", ".metadata"].map(|ext| into.at(&format!("o{k}.atmos{ext}")))
            })
            .collect();
        let mut parts: Vec<&str> = of["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        parts.sort_unstable();
        let mut wanted: Vec<&str> = files.iter().map(String::as_str).collect();
        wanted.sort_unstable();
        assert_eq!(parts, wanted);
        let sets = of["object_output"]["sets"].as_array().unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0]["stream_start"], begins(3));
        assert_eq!(sets[1]["stream_start"], begins(16));
        for (set, groups) in sets.iter().zip([8, 6]) {
            assert_eq!(set["samples"], groups * 1536 - 256);
            assert_eq!(set["flushed_tail_samples"], 1217);
        }
        assert_eq!(of["delivery"]["status"], "complete");
        let rows: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for row in &rows {
            check_schema(EVENTS, row);
        }
        let last = rows.last().unwrap();
        assert_eq!(
            (&last["type"], &last["exit_code"]),
            (&json!("finish"), &json!(0))
        );
        assert_eq!(last["delivery"], of["delivery"]);
        for name in ["l.json", "l.002.json"] {
            let losses = std::fs::read(into.at(name)).unwrap();
            check_schema(LOSSES, &serde_json::from_slice(&losses).unwrap());
        }
    }
    dir.remove();
}

/// A mono file of each loudspeaker holds the channel of the one file of all,
/// ahead of the objects too; a set has no such files.
#[test]
fn r20_p7_split_mono_is_of_a_render_that_begins_with_channels() {
    let dir = Dir::new("mono");
    let stream = [plain(FIVE, 3), scene(0, 5)].concat();
    let render = ["--render", "5.1", "--format", "pcm"];
    let (ran, whole) = every_way(&dir, &stream, &render, "o.pcm");
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let whole = std::fs::read(whole.at("o.pcm")).unwrap();
    assert_eq!(whole.len(), (8 * 1536 - 256) * 6 * 4);
    let mono = [&render[..], &["--split-mono"]].concat();
    let (ran, made) = every_way(&dir, &stream, &mono, "o.pcm");
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let rows: Vec<&[u8]> = whole.chunks(6 * 4).collect();
    for (k, label) in ["L", "R", "C", "LFE", "Ls", "Rs"].iter().enumerate() {
        let one = std::fs::read(made.at(&format!("o.{label}.pcm"))).unwrap();
        let column: Vec<u8> = rows
            .iter()
            .flat_map(|row| &row[k * 4..][..4])
            .copied()
            .collect();
        assert!(one == column, "{label}");
        assert!(one[..3 * 1536 * 4].iter().any(|b| *b != 0), "{label}");
    }
    let input = dir.file("in.ec3", &stream);
    let into = dir.empty("refused");
    let split = ["--on-layout-change", "split", "--split-mono"];
    let args = ["decode", &input, "--format", "damf", "-o", &into.at("o")];
    let ran = oadec(&[&args[..], &split].concat(), None);
    assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
    assert!(into.names().is_empty());
    dir.remove();
}

/// Channels beside objects, ahead of them and behind, that all sound: the
/// render is whole and exits 0. A set has the time ahead silent and exits 7.
#[test]
fn r20_p7_channels_beside_objects_are_the_same_in_a_track() {
    let dir = Dir::new("beside");
    let height = fixture("joc-512-tones.ec3");
    for (what, stream, groups) in [
        ("ahead", [plain(FIVE, 6), scene(0, 6)].concat(), 12),
        ("5.0", [scene(0, 6), plain("eac3-50.ec3", 6)].concat(), 12),
        (
            "2.0",
            [scene(0, 6), plain("eac3-20-48000.ec3", 6)].concat(),
            12,
        ),
        (
            "ahead of 5.1.2",
            [plain(FIVE, 4), height.clone()].concat(),
            0,
        ),
        (
            "behind 5.1.2",
            [height.clone(), plain(FIVE, 9), height.clone()].concat(),
            57,
        ),
    ] {
        let render = ["--render", "5.1.2", "--format", "pcm"];
        let (ran, made) = every_way(&dir, &stream, &render, "o.pcm");
        assert_eq!(ran.status.code(), Some(0), "{what}: {}", text(&ran.stderr));
        let samples = std::fs::read(made.at("o.pcm")).unwrap().len() / 32;
        assert!(
            groups == 0 || samples == groups * 1536 - 256,
            "{what}: {samples}"
        );
    }
    let stream = [plain(FIVE, 6), scene(0, 6)].concat();
    let (ran, made) = every_way(&dir, &stream, &["--format", "damf"], "o");
    assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
    assert_eq!(made.names().len(), 3);
    dir.remove();
}

/// A render of a pipe looks for the first objects in 64 MiB of the stream: of
/// a track those are its own bytes, whatever else the file has between them.
#[test]
fn r20_p7_the_limit_of_a_pipe_is_of_the_bytes_of_the_stream() {
    let dir = Dir::new("limit");
    let into = dir.empty("out");
    let out = into.at("o.wav");
    let render = |input: &str, bytes: Option<&[u8]>| {
        oadec(&["decode", input, "--render", "5.1", "-o", &out], bytes)
    };
    let small = [plain(FIVE, 4), scene(0, 4)].concat();
    // five pictures are ahead of the first objects
    let film_of = film(&small, HELD / 4);
    assert!(film_of.len() > 2 * HELD);
    let ran = render("-", Some(&film_of));
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(into.names(), ["o.wav"]);
    std::fs::remove_file(&out).unwrap();

    let of = plain(FIVE, 1).len();
    let long = plain(FIVE, HELD / of + 2);
    let words = "the same stream given by its name is read up to them";
    let track = film(&long, 10);
    for bytes in [&long, &track] {
        let ran = render("-", Some(bytes));
        let said = text(&ran.stderr);
        assert_eq!(ran.status.code(), Some(2), "{said}");
        assert!(
            said.contains("in the first 64 MiB of a stream") && said.contains(words),
            "{said}"
        );
        assert!(into.names().is_empty());
    }
    // the file is read on to its end, and has no objects
    let ran = render(&dir.file("long.mkv", &track), None);
    let said = text(&ran.stderr);
    assert_eq!(ran.status.code(), Some(2), "{said}");
    assert!(
        said.contains("the first frame carries no JOC payload"),
        "{said}"
    );
    assert!(!said.contains("64 MiB"), "{said}");
    dir.remove();
}
