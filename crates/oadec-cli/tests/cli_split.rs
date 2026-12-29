//! `--on-layout-change split`: a stream whose layout changes is written to
//! one file a layout, each part with its own header, the parts together
//! every sample once and nothing shifted.
//!
//! The streams are fixtures laid end to end, and one fixture whose dependent
//! substream leaves and comes back.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::{FrameHeader, StreamType};
use serde_json::Value;

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run oadec")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-split-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(name: &str) -> Vec<u8> {
    let cli = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let eac3 = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-eac3/tests/fixtures");
    std::fs::read(cli.join(name))
        .or_else(|_| std::fs::read(eac3.join(name)))
        .expect("the fixture")
}

/// `decode` of `bytes` written to `dir/<tag>.in`, with `args`, to `out`.
fn decode(dir: &Path, tag: &str, bytes: &[u8], args: &[&str], out: &Path) -> Output {
    let input = dir.join(format!("{tag}.in"));
    std::fs::write(&input, bytes).unwrap();
    let mut all = vec!["decode", input.to_str().unwrap()];
    all.extend_from_slice(args);
    all.extend_from_slice(&["-o", out.to_str().unwrap()]);
    oadec(&all)
}

/// The samples a decode of `bytes` alone writes as headerless PCM.
fn alone(dir: &Path, tag: &str, bytes: &[u8], args: &[&str]) -> Vec<u8> {
    let out = dir.join(format!("{tag}.alone.pcm"));
    let mut all = vec!["--format", "pcm"];
    all.extend_from_slice(args);
    let ran = decode(dir, tag, bytes, &all, &out);
    assert!(
        matches!(ran.status.code(), Some(0 | 7)),
        "{tag}: {}",
        text(&ran.stderr)
    );
    std::fs::read(&out).expect("written")
}

/// The `fmt ` fields and the `data` payload of a WAVE file.
fn wave(bytes: &[u8]) -> (u16, u32, &[u8]) {
    let (mut at, mut fmt, mut data) = (12, None, None);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at += 8 + size + size % 2;
    }
    let fmt = fmt.expect("a fmt chunk");
    (
        u16::from_le_bytes([fmt[2], fmt[3]]),
        u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
        data.expect("a data chunk"),
    )
}

fn report(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("the report")).expect("JSON")
}

/// The changes a report lists: unit, byte, and the channels after, if any.
fn changes(report: &Value) -> Vec<(u64, u64, Option<u64>)> {
    report["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|e| e["event"] == "config_change")
        .map(|e| {
            assert_eq!(e["policy"], "split");
            (
                e["unit"].as_u64().unwrap(),
                e["byte_offset"].as_u64().unwrap(),
                e["new"]["channels"].as_u64(),
            )
        })
        .collect()
}

/// A TrueHD stream that goes from 44.1 kHz stereo to 88.2 kHz 5.1: two
/// parts, each the samples of its stream decoded alone, each WAVE part with
/// its own channels and rate; the change followed is no fault.
#[test]
fn a_truehd_stream_is_split_where_its_configuration_changes() {
    let dir = temp("truehd");
    let (a, b) = (fixture("truehd-20-44k.thd"), fixture("truehd-51-88k.thd"));
    let both = [a.clone(), b.clone()].concat();
    let (alone_a, alone_b) = (alone(&dir, "a", &a, &[]), alone(&dir, "b", &b, &[]));
    let out = dir.join("out.pcm");
    let report_path = dir.join("report.json");
    let ran = decode(
        &dir,
        "both",
        &both,
        &[
            "--format",
            "pcm",
            "--on-layout-change",
            "split",
            "--report",
            report_path.to_str().unwrap(),
        ],
        &out,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(std::fs::read(&out).unwrap() == alone_a, "the first part");
    assert!(
        std::fs::read(dir.join("out.002.pcm")).unwrap() == alone_b,
        "the second part"
    );
    assert!(!dir.join("out.003.pcm").exists());
    let said = report(&report_path);
    assert_eq!(said["verdict"], "clean");
    assert_eq!(changes(&said), [(111, a.len() as u64, Some(6))]);
    assert_eq!(said["parts"].as_array().map(Vec::len), Some(2));
    // WAVE: each part has the header of its own samples
    let out = dir.join("out.wav");
    let ran = decode(
        &dir,
        "both",
        &both,
        &["--format", "wav", "--on-layout-change", "split"],
        &out,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let (first, second) = (
        std::fs::read(&out).unwrap(),
        std::fs::read(dir.join("out.002.wav")).unwrap(),
    );
    let (ch, rate, data) = wave(&first);
    assert_eq!((ch, rate), (2, 44_100));
    assert!(data == alone_a.as_slice());
    let (ch, rate, data) = wave(&second);
    assert_eq!((ch, rate), (6, 88_200));
    assert!(data == alone_b.as_slice());
    std::fs::remove_dir_all(&dir).ok();
}

/// A presentation a change takes away ends its part, nothing is written
/// while it is gone, and the change that brings it back opens the next part:
/// the object presentation of a scene, a stereo stream that has none, and
/// the scene again. Each sample-rate change starts its timing model again.
#[test]
fn a_presentation_gone_and_back_is_two_parts_and_no_silence() {
    let dir = temp("gone");
    let scene = fixture("authored-scene.mlp");
    let stereo = fixture("truehd-20-44k.thd");
    let stream = [scene.clone(), stereo.clone(), scene.clone()].concat();
    let objects = alone(&dir, "scene", &scene, &["-p", "3"]);
    let out = dir.join("objects");
    let report_path = dir.join("report.json");
    let ran = decode(
        &dir,
        "gone",
        &stream,
        &[
            "-p",
            "3",
            "--format",
            "pcm",
            "--on-layout-change",
            "split",
            "--report",
            report_path.to_str().unwrap(),
        ],
        &out,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(std::fs::read(&out).unwrap() == objects, "the first part");
    assert!(
        std::fs::read(dir.join("objects.002")).unwrap() == objects,
        "the second part"
    );
    assert!(!dir.join("objects.003").exists());
    let said = report(&report_path);
    assert_eq!(
        changes(&said),
        [
            (2400, scene.len() as u64, None),
            (2511, (scene.len() + stereo.len()) as u64, Some(12))
        ]
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The frame groups of a stream.
fn groups(stream: &[u8]) -> Vec<Vec<Vec<u8>>> {
    let mut out: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let header = FrameHeader::parse(&stream[at..]).expect("frames");
        let frame = stream[at..at + header.frame_bytes].to_vec();
        match (header.stream_type, out.last_mut()) {
            (StreamType::Dependent, Some(group)) => group.push(frame),
            _ => out.push(vec![frame]),
        }
        at += header.frame_bytes;
    }
    out
}

/// An E-AC-3 programme of 5.1 for ten groups, 7.1 for twenty, and 5.1 again:
/// the 7.1 programme with its dependent substream left out of the first and
/// the last ten groups. Three parts, of 6, 8 and 6 channels, every group
/// once; the first and the last are the samples the decode that keeps the
/// first layout writes there, since a 5.1 group is the same either way.
#[test]
fn an_eac3_programme_is_split_where_its_channels_change() {
    let dir = temp("eac3");
    let stream: Vec<u8> = groups(&fixture("eac3-71-tones.ec3"))
        .into_iter()
        .enumerate()
        .flat_map(|(i, g)| {
            if (10..30).contains(&i) {
                g
            } else {
                g[..1].to_vec()
            }
        })
        .flatten()
        .collect();
    let fixed = alone(&dir, "fixed", &stream, &[]);
    let group = 1536 * 6 * 4;
    assert_eq!(fixed.len(), 40 * group);
    let out = dir.join("out.wav");
    let report_path = dir.join("report.json");
    let ran = decode(
        &dir,
        "follow",
        &stream,
        &[
            "--format",
            "wav",
            "--on-layout-change",
            "split",
            "--report",
            report_path.to_str().unwrap(),
        ],
        &out,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let parts: Vec<Vec<u8>> = ["out.wav", "out.002.wav", "out.003.wav"]
        .iter()
        .map(|n| std::fs::read(dir.join(n)).expect("a part"))
        .collect();
    assert!(!dir.join("out.004.wav").exists());
    let shapes: Vec<(u16, u32, usize)> = parts
        .iter()
        .map(|p| {
            let (ch, rate, data) = wave(p);
            (ch, rate, data.len() / (usize::from(ch) * 4))
        })
        .collect();
    assert_eq!(
        shapes,
        [
            (6, 48_000, 10 * 1536),
            (8, 48_000, 20 * 1536),
            (6, 48_000, 10 * 1536)
        ]
    );
    assert!(wave(&parts[0]).2 == &fixed[..10 * group]);
    assert!(wave(&parts[2]).2 == &fixed[30 * group..]);
    let said = report(&report_path);
    assert_eq!(said["verdict"], "clean");
    let told: Vec<(u64, Option<u64>)> = changes(&said).iter().map(|c| (c.0, c.2)).collect();
    assert_eq!(told, [(10, Some(8)), (30, Some(6))]);
    std::fs::remove_dir_all(&dir).ok();
}

/// With `--split-mono`, each part is split by the labels of its own layout,
/// the part's name first and the label after it (`m.L.wav`, then
/// `m.002.L.wav`): each file the channel of the part it is of, with its
/// rate, on a TrueHD stream that goes from 2.0 to 5.1 and on an E-AC-3
/// programme that goes from 2.0 to 7.1. The report lists the files part
/// after part.
#[test]
fn a_split_output_splits_each_part_by_its_own_labels() {
    let dir = temp("mono");
    for (case, a, b, bytes) in [
        ("thd", "truehd-20-44k.thd", "truehd-51-88k.thd", 3),
        ("ec3", "eac3-20-coupled.ec3", "eac3-71-tones.ec3", 4),
    ] {
        let both = [fixture(a), fixture(b)].concat();
        let whole = dir.join(format!("{case}.w.wav"));
        let ran = decode(&dir, case, &both, &["--on-layout-change", "split"], &whole);
        assert!(
            matches!(ran.status.code(), Some(0 | 7)),
            "{case}: {}",
            text(&ran.stderr)
        );
        let report_path = dir.join(format!("{case}.json"));
        let mono = dir.join(format!("{case}.m.wav"));
        let ran = decode(
            &dir,
            case,
            &both,
            &[
                "--on-layout-change",
                "split",
                "--split-mono",
                "--report",
                report_path.to_str().unwrap(),
            ],
            &mono,
        );
        assert!(
            matches!(ran.status.code(), Some(0 | 7)),
            "{case}: {}",
            text(&ran.stderr)
        );
        assert!(!mono.exists(), "the output named is not made");
        let said = report(&report_path);
        assert_eq!(said["split_mono"], true);
        let files: Vec<PathBuf> = said["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| PathBuf::from(p.as_str().unwrap()))
            .collect();
        // every part of the decode without --split-mono, in order
        let wholes: Vec<PathBuf> = std::iter::once(whole.clone())
            .chain(
                (2..)
                    .map(|k| dir.join(format!("{case}.w.{k:03}.wav")))
                    .take_while(|p| p.exists()),
            )
            .collect();
        assert!(wholes.len() >= 2, "{case}");
        let mut seen = 0;
        for (k, part) in wholes.iter().enumerate() {
            let bytes_of_part = std::fs::read(part).unwrap();
            let (channels, rate, data) = wave(&bytes_of_part);
            let prefix = if k == 0 {
                format!("{case}.m.")
            } else {
                format!("{case}.m.{:03}.", k + 1)
            };
            let mine: Vec<&PathBuf> = files[seen..seen + usize::from(channels)].iter().collect();
            seen += usize::from(channels);
            for (c, file) in mine.iter().enumerate() {
                let name = file.file_name().unwrap().to_str().unwrap();
                let label = name
                    .strip_prefix(&prefix)
                    .and_then(|l| l.strip_suffix(".wav"));
                assert!(
                    label.is_some_and(|l| !l.contains('.') && l.parse::<u32>().is_err()),
                    "{case}: {name}"
                );
                // a label of the part's own layout, not the number a file
                // of a channel without a name takes
                assert!(
                    label.is_some_and(|l| !l
                        .strip_prefix("ch")
                        .is_some_and(|n| n.parse::<u32>().is_ok())),
                    "{case}: {name} is not named by its layout"
                );
                let one = std::fs::read(file).unwrap();
                let (one_channels, one_rate, one_data) = wave(&one);
                assert_eq!((one_channels, one_rate), (1, rate), "{name}");
                let want: Vec<u8> = data
                    .chunks_exact(bytes * usize::from(channels))
                    .flat_map(|f| f[c * bytes..(c + 1) * bytes].to_vec())
                    .collect();
                assert!(one_data == want.as_slice(), "{name}");
            }
        }
        assert_eq!(seen, files.len(), "{case}: {files:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// An output named without an extension is split as one with: the part's
/// name first, its number included, and the label after it (`x.L`, then
/// `x.002.L`), never the label before the number (`x.L.002`), which would
/// take the number for an extension.
#[test]
fn r11_p9_a_split_output_without_an_extension_names_the_part_first() {
    let dir = temp("bare");
    let both = [fixture("truehd-20-44k.thd"), fixture("truehd-51-88k.thd")].concat();
    let out = dir.join("x");
    let ran = decode(
        &dir,
        "bare",
        &both,
        &["--on-layout-change", "split", "--split-mono"],
        &out,
    );
    assert!(
        matches!(ran.status.code(), Some(0 | 7)),
        "{}",
        text(&ran.stderr)
    );
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("x."))
        .collect();
    names.sort();
    let (second, first): (Vec<&String>, Vec<&String>) =
        names.iter().partition(|n| n.starts_with("x.002."));
    assert_eq!(first.len(), 2, "{names:?}");
    assert_eq!(second.len(), 6, "{names:?}");
    for name in &names {
        let label = name.rsplit('.').next().unwrap();
        assert!(label.parse::<u32>().is_err(), "{name} ends in a number");
    }
    for name in first {
        assert!(name.matches('.').count() == 1, "{name}");
    }
    for name in second {
        assert!(name.matches('.').count() == 2, "{name}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A part that cannot be made fails the write of the decode, which takes
/// back every part, the first one written and closed too (exit 2); what
/// stood in the way stays.
#[test]
fn a_part_that_cannot_be_made_takes_back_the_parts_before_it() {
    let dir = temp("unmade");
    let (a, b) = (fixture("truehd-20-44k.thd"), fixture("truehd-51-88k.thd"));
    let both = [a, b].concat();
    std::fs::create_dir_all(dir.join("out.002.wav").join("inside")).unwrap();
    let out = dir.join("out.wav");
    let ran = decode(&dir, "both", &both, &["--on-layout-change", "split"], &out);
    assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
    assert!(!out.exists(), "the first part goes");
    assert!(dir.join("out.002.wav").join("inside").is_dir());
    std::fs::remove_dir_all(&dir).ok();
}

/// Split cannot go to standard output, and an object output takes no
/// layout policy.
#[test]
fn split_is_refused_where_it_has_no_files_to_write() {
    let dir = temp("refused");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/truehd-20-44k.thd");
    let ran = oadec(&[
        "decode",
        path.to_str().unwrap(),
        "--on-layout-change",
        "split",
        "-o",
        "-",
    ]);
    assert_eq!(ran.status.code(), Some(2));
    assert!(
        text(&ran.stderr).contains("--on-layout-change split"),
        "{}",
        text(&ran.stderr)
    );
    assert!(ran.stdout.is_empty());
    let out = dir.join("scene");
    let ran = oadec(&[
        "decode",
        path.to_str().unwrap(),
        "--format",
        "damf",
        "--on-layout-change",
        "split",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(ran.status.code(), Some(2));
    std::fs::remove_dir_all(&dir).ok();
}

/// `oadec decode -` of `bytes` given on standard input, with `args`.
fn decode_stdin(bytes: &[u8], args: &[&str]) -> Output {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().unwrap();
    let bytes = bytes.to_vec();
    let feeding = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let ran = child.wait_with_output().expect("ran");
    feeding.join().unwrap();
    ran
}

/// The files of DAMF set `base` but its header, which names them.
fn damf_set(base: &Path) -> (Vec<u8>, Vec<u8>) {
    let file = |ext: &str| {
        let mut path = base.as_os_str().to_os_string();
        path.push(ext);
        std::fs::read(PathBuf::from(path)).expect("written")
    };
    (file(".atmos.audio"), file(".atmos.metadata"))
}

/// A TrueHD stream whose object presentation goes away and comes back
/// (a stereo stream in the middle) is written to a DAMF set before the
/// gap and one after it under split, each as the object part alone writes
/// it, from a file and from standard input alike; the loss report is one
/// a set. Without split the output ends where the presentation goes away.
/// The two sample rates have separate clocks. A split follows both changes.
#[test]
fn a_truehd_object_output_is_split_into_sets() {
    let dir = temp("damf");
    let scene = fixture("authored-scene.mlp");
    let both = [scene.clone(), fixture("truehd-20-44k.thd"), scene.clone()].concat();
    let alone = dir.join("alone");
    let ran = decode(&dir, "alone", &scene, &["--format", "damf"], &alone);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let split = ["--format", "damf", "--on-layout-change", "split"];
    let file = dir.join("file");
    let losses = dir.join("losses.json");
    let mut args = split.to_vec();
    args.extend_from_slice(&["--loss-report", losses.to_str().unwrap()]);
    let ran = decode(&dir, "both", &both, &args, &file);
    let said = text(&ran.stderr);
    assert_eq!(ran.status.code(), Some(0), "{said}");
    assert!(
        said.contains("split at access unit 2400 (byte 546456): the presentation is not in"),
        "{said}"
    );
    assert_eq!(damf_set(&file), damf_set(&alone), "the first set");
    assert_eq!(
        damf_set(&dir.join("file.002")),
        damf_set(&alone),
        "the second set"
    );
    assert!(!dir.join("file.003.atmos").exists());
    assert!(losses.exists() && dir.join("losses.002.json").exists());
    let piped = dir.join("piped");
    let mut args = split.to_vec();
    args.extend_from_slice(&["-o", piped.to_str().unwrap()]);
    let ran = decode_stdin(&both, &args);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(
        damf_set(&piped),
        damf_set(&alone),
        "the first set read once"
    );
    assert_eq!(damf_set(&dir.join("piped.002")), damf_set(&alone));
    // ADM: a file a set
    let adm = dir.join("adm");
    let ran = decode(
        &dir,
        "both",
        &both,
        &["--format", "adm", "--on-layout-change", "split"],
        &adm,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(dir.join("adm.wav").exists() && dir.join("adm.002.wav").exists());
    // without split: one set, the first part's, partial
    let stop = dir.join("stop");
    let ran = decode(&dir, "both", &both, &["--format", "damf"], &stop);
    assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
    assert!(!text(&ran.stderr).contains("split at"));
    assert_eq!(damf_set(&dir.join("stop.partial")), damf_set(&alone));
    assert!(!dir.join("stop.atmos").exists());
    assert!(!dir.join("stop.002.partial.atmos").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// The loss report of the second set may not take the name of a file of the
/// first, which no run has made yet: that is refused before anything is
/// opened.
#[test]
fn r19_p2_the_loss_report_of_a_part_is_no_file_of_another_set() {
    let dir = temp("losses-of-a-part");
    let scene = fixture("authored-scene.mlp");
    let both = [scene.clone(), fixture("truehd-20-44k.thd"), scene].concat();
    let split = ["--on-layout-change", "split", "--loss-report"];
    let out = dir.join("film.002");
    for (format, losses, refused) in [
        ("damf", "film.atmos", true),
        ("adm", "film.wav", true),
        ("damf", "film.json", false),
    ] {
        let losses = dir.join(losses);
        let mut args = vec!["--format", format];
        args.extend(split);
        args.push(losses.to_str().unwrap());
        let ran = decode(&dir, "both", &both, &args, &out);
        let said = text(&ran.stderr);
        let code = if refused { 2 } else { 0 };
        assert_eq!(ran.status.code(), Some(code), "{format}: {said}");
        let made = std::fs::read_dir(&dir).unwrap().filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("film")
        });
        assert_eq!(made.count(), if refused { 0 } else { 2 * 3 + 2 }, "{said}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The loss reports of the sets are on the disk before one of them takes its
/// name: where that of the second set cannot get there, the first is not
/// written either.
#[test]
fn r19_p2_the_loss_reports_of_the_parts_take_their_names_once_all_are_on_the_disk() {
    let dir = temp("losses-no-disk");
    let scene = fixture("authored-scene.mlp");
    let both = [scene.clone(), fixture("truehd-20-44k.thd"), scene].concat();
    let [first, second] =
        ["l.fails-to-sync.json", "l.fails-to-sync.002.json"].map(|name| dir.join(name));
    let mut args = vec!["--format", "damf", "--on-layout-change", "split"];
    args.extend(["--loss-report", first.to_str().unwrap()]);
    // the one of the first set is new, which nothing is asked of
    std::fs::write(&second, b"old").unwrap();
    let ran = decode(&dir, "both", &both, &args, &dir.join("film"));
    let said = text(&ran.stderr);
    assert_eq!(ran.status.code(), Some(2), "{said}");
    assert!(said.contains("l.fails-to-sync.002.json"), "{said}");
    assert!(!first.exists(), "{said}");
    assert_eq!(std::fs::read(&second).unwrap(), b"old", "{said}");
    std::fs::remove_file(&second).unwrap();
    let ran = decode(&dir, "both", &both, &args, &dir.join("film"));
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(first.exists() && second.exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// Split of an object output is for a TrueHD stream: the object output of
/// an E-AC-3 programme and a render refuse it, and an object output still
/// refuses stop and fixed.
#[test]
fn object_split_is_refused_where_it_has_no_sets_to_write() {
    let dir = temp("damf-refused");
    let out = dir.join("out");
    for (stream, args, words) in [
        (
            "authored-scene.ec3",
            vec!["--format", "damf", "--on-layout-change", "split"],
            "the object output of an E-AC-3 programme takes no --on-layout-change",
        ),
        (
            "authored-scene.mlp",
            vec!["--render", "2.0", "--on-layout-change", "split"],
            "--on-layout-change and --start are of a decode of channels",
        ),
        (
            "authored-scene.mlp",
            vec!["--format", "damf", "--on-layout-change", "stop"],
            "--on-layout-change says what a decode to samples",
        ),
        (
            "authored-scene.mlp",
            vec!["--format", "adm", "--on-layout-change", "fixed"],
            "--on-layout-change says what a decode to samples",
        ),
    ] {
        let ran = decode(&dir, "in", &fixture(stream), &args, &out);
        let said = text(&ran.stderr);
        assert_eq!(ran.status.code(), Some(2), "{stream} {args:?}: {said}");
        assert!(said.contains(words), "{stream} {args:?}: {said}");
    }
    assert!(!dir.join("out.atmos").exists() && !dir.join("out.wav").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// `frame` as dependent substream `id`, and with the channel map `map` where
/// one is given: the same audio, said to be other channels.
fn dependent(frame: &[u8], id: u8, map: Option<u16>) -> Vec<u8> {
    let mut frame = frame.to_vec();
    frame[2] = frame[2] & !0x38 | id << 3;
    if let Some(map) = map {
        // the map follows compre, compr where there is one, and chanmape
        let at = if frame[50 / 8] >> (7 - 50 % 8) & 1 == 1 {
            60
        } else {
            52
        };
        for k in 0..16 {
            let (byte, shift) = ((at + k) / 8, 7 - (at + k) % 8);
            frame[byte] = frame[byte] & !(1 << shift) | ((map >> (15 - k) & 1) as u8) << shift;
        }
    }
    oadec_eac3::repair::fix_crcs(&mut frame).expect("a whole syncframe");
    frame
}

/// A programme of twelve channels in two dependent substreams, Ls, Rs, Lrs and
/// Rrs in one and Vhl, Vhr, Lts and Rts in the other, that change places after
/// twenty of forty groups. The channels are the same, so the programme is: no
/// policy cuts or splits the output, `verify` finds nothing, and in either
/// order of the channels each goes on where it was, as in the stream whose
/// substreams stay where they are.
#[test]
fn r20_p8_channels_that_change_substreams_are_no_change_of_layout() {
    let dir = temp("places");
    let stream = |swapped: bool| -> Vec<u8> {
        let groups = groups(&fixture("eac3-71-tones.ec3")).into_iter();
        let frames = groups.enumerate().flat_map(|(n, group)| {
            let (rear, height) = (None, Some(0x0014));
            let [first, second] = if swapped && n >= 20 {
                [height, rear]
            } else {
                [rear, height]
            };
            [
                group[0].clone(),
                dependent(&group[1], 0, first),
                dependent(&group[1], 1, second),
            ]
        });
        frames.flatten().collect()
    };
    let (stays, swaps) = (stream(false), stream(true));
    let group = 1536 * 12 * 4;
    // the group in which the overlap is of the one that had the number before
    let same = |one: &[u8], two: &[u8]| {
        one.len() == 40 * group
            && two.len() == one.len()
            && one[..20 * group] == two[..20 * group]
            && one[21 * group..] == two[21 * group..]
    };
    let mut orders = Vec::new();
    for order in ["interchange", "stream"] {
        let args = ["--order", order, "--no-dither"];
        let want = alone(&dir, "stays", &stays, &args);
        for policy in ["stop", "fixed", "split"] {
            let what = format!("{order}, {policy}");
            let out = dir.join(format!("{order}-{policy}.wav"));
            let args = [&args[..], &["--on-layout-change", policy]].concat();
            let ran = decode(&dir, "swaps", &swaps, &args, &out);
            assert_eq!(ran.status.code(), Some(0), "{what}: {}", text(&ran.stderr));
            let file = std::fs::read(&out).expect("written");
            let (channels, _, data) = wave(&file);
            assert_eq!(channels, 12, "{what}");
            assert!(same(data, &want), "{what}");
            assert!(!dir.join(format!("{order}-{policy}.002.wav")).exists());
        }
        let args = [&["--format", "pcm"], &args[..]].concat();
        let ran = decode(&dir, "swaps", &swaps, &args, Path::new("-"));
        assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
        assert!(same(&ran.stdout, &want), "{order}, to standard output");
        orders.push(want);
    }
    assert!(orders[0] != orders[1]);
    let input = dir.join("swaps.in");
    let ran = oadec(&["verify", input.to_str().unwrap()]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stdout));
    std::fs::remove_dir_all(&dir).ok();
}

/// Eight damaged bytes before a 7.1 programme, and a damaged dependent frame
/// in its first group: the output is one file of eight channels, whichever
/// the policy.
#[test]
fn r20_p8_a_short_damaged_beginning_is_no_change_of_layout() {
    let dir = temp("short-beginning");
    let mut groups = groups(&fixture("eac3-71-tones.ec3"));
    groups.truncate(6);
    let mut short = groups[0][0][..8].to_vec();
    short[2..4].copy_from_slice(&[0, 3]);
    let middle = groups[0][1].len() / 2;
    groups[0][1][middle] ^= 0x5A;
    let stream = [short, groups.concat().concat()].concat();
    for policy in ["stop", "fixed", "split"] {
        let out = dir.join(format!("{policy}.wav"));
        let args = ["--on-layout-change", policy];
        let ran = decode(&dir, "in", &stream, &args, &out);
        let said = text(&ran.stderr);
        assert_eq!(ran.status.code(), Some(7), "{policy}: {said}");
        let file = std::fs::read(&out).expect("written under its own name");
        let (channels, _, data) = wave(&file);
        let samples = 8 * 16 + 6 * 1536;
        assert_eq!(
            (channels, data.len()),
            (8, samples * 8 * 4),
            "{policy}: {said}"
        );
        assert!(!dir.join(format!("{policy}.002.wav")).exists(), "{policy}");
    }
    std::fs::remove_dir_all(&dir).ok();
}
