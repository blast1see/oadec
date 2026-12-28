//! A TrueHD stream that lost access units between two restart headers, as
//! the commands give it: where that is told, what `--on-burst` mutes, and
//! what stays as it was (docs/truehd.md, *After a loss*).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

#[path = "support/schema.rs"]
mod schema;

/// Objects and beds, a restart header every 125 access units of 40 samples.
const SCENE: &str = "tests/fixtures/authored-scene.mlp";

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-burst-{tag}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn oadec(args: &[&str], stdin: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        // a command that refuses its options does not read
        scope.spawn(move || drop(pipe.write_all(stdin.unwrap_or_default())));
        child.wait_with_output().unwrap()
    })
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Where each access unit of `stream` begins, and where the last one ends.
fn starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    while let Some(head) = stream
        .get(starts[starts.len() - 1]..)
        .filter(|s| s.len() > 1)
    {
        let words = usize::from(head[0] & 15) << 8 | usize::from(head[1]);
        starts.push(starts[starts.len() - 1] + 2 * words);
    }
    starts
}

/// The scene without its access unit `lost`, and the byte it was at.
fn without(lost: usize) -> (Vec<u8>, usize) {
    let mut stream = std::fs::read(SCENE).unwrap();
    let starts = starts(&stream);
    stream.drain(starts[lost]..starts[lost + 1]);
    (stream, starts[lost])
}

/// `value`, held to the schema `root`.
fn held(root: &str, value: &Value) {
    let root: Value = serde_json::from_str(root).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:#?}");
}

const REPORT: &str = include_str!("../../../docs/schemas/decode-report.schema.json");
const EVENTS: &str = include_str!("../../../docs/schemas/events.schema.json");

/// Decodes `path` (or `stdin`) to `name` in `dir`: the output of the run, its
/// report and the files it wrote but for the reports and the names in them.
fn decode(
    dir: &Path,
    name: &str,
    path: &str,
    stdin: Option<&[u8]>,
    options: &[&str],
) -> (Output, Value, Vec<Vec<u8>>) {
    let into = dir.join(name);
    std::fs::create_dir(&into).unwrap();
    let target = into.join("out");
    let mut args = vec!["decode", path, "--json", "-o", target.to_str().unwrap()];
    args.extend(options);
    let out = oadec(&args, stdin);
    let report: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{name}: {e}: {}", stderr(&out)));
    held(REPORT, &report);
    let mut files: Vec<_> = std::fs::read_dir(&into)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    let files = files.iter().map(|path| std::fs::read(path).unwrap());
    (out, report, files.collect())
}

/// The samples of a headerless output of 32-bit floats, `channels` in a row.
fn rows(pcm: &[u8], channels: usize) -> Vec<Vec<f32>> {
    pcm.chunks_exact(4 * channels)
        .map(|row| {
            let samples = row.as_chunks::<4>().0.iter();
            samples.map(|v| f32::from_le_bytes(*v)).collect()
        })
        .collect()
}

#[test]
fn a_burst_after_a_loss_is_muted_and_nothing_else_changes() {
    let dir = temp("mute");
    let (stream, byte) = without(14);
    let path = dir.join("cut.mlp");
    std::fs::write(&path, &stream).unwrap();
    let path = path.to_str().unwrap();
    // the unit after it begins at sample 560, and the next restart header is
    // that of unit 125
    let (from, to) = (14 * 40, 124 * 40);
    for (n, (options, channels)) in [
        (&["--format", "pcm"][..], 8),
        (&["--format", "pcm", "-p", "3"], 12),
        (&["--format", "pcm", "--render", "7.1.4"], 12),
    ]
    .into_iter()
    .enumerate()
    {
        let with = |more: &[&'static str]| {
            let mut all = options.to_vec();
            all.extend(["--sample-format", "f32"]);
            all.extend(more);
            all
        };
        let name = |tag: &str| format!("{tag}{n}");
        let (ran, report, files) = decode(&dir, &name("mute"), path, None, &with(&[]));
        assert_eq!(ran.status.code(), Some(7), "{}", stderr(&ran));
        let suspect = &report["delivery"]["suspect"];
        assert_eq!(suspect["count"], 1, "{report}");
        let place = &suspect["places"][0];
        assert_eq!(place["byte_offset"], byte);
        assert_eq!(
            (&place["sample"], &place["samples"]),
            (&from.into(), &(to - from).into())
        );
        let first = place["muted"]["sample"].as_u64().unwrap() as usize;
        assert!((from..to).contains(&first));
        assert_eq!(suspect["muted_samples"], to - first);
        let text = dir.join(name("text"));
        let mut args = vec!["decode", path, "-o", text.to_str().unwrap()];
        args.extend(with(&[]));
        let ran = oadec(&args, None);
        let said = stderr(&ran);
        assert_eq!(ran.status.code(), Some(7), "{said}");
        assert!(
            said.contains(&format!(
                "suspect: access units are missing right before byte {byte} (output sample {from})"
            )),
            "{said}"
        );
        assert!(
            said.contains(&format!(" muted from sample {first} on")),
            "{said}"
        );
        assert!(said.contains(&format!(
            "{} samples muted in bursts after a loss",
            to - first
        )));

        let asked = with(&["--on-burst", "mute"]);
        let (_, _, same) = decode(&dir, &name("asked"), path, None, &asked);
        assert_eq!(files, same, "muting is the default");
        let (_, piped, same) = decode(&dir, &name("pipe"), "-", Some(&stream), &with(&[]));
        assert_eq!(files, same, "a pipe gives the same");
        assert_eq!(piped["delivery"]["suspect"], *suspect);

        let (ran, report, kept) = decode(
            &dir,
            &name("keep"),
            path,
            None,
            &with(&["--on-burst", "keep"]),
        );
        assert!(!stderr(&ran).contains("muted"), "{}", stderr(&ran));
        let told = &report["delivery"]["suspect"]["places"][0];
        assert!(told["muted"].is_null());
        assert_eq!(told["peak_dbfs"], place["peak_dbfs"]);
        let (muted, kept) = (rows(&files[0], channels), rows(&kept[0], channels));
        assert_eq!(muted.len(), kept.len());
        // a render delays nothing with the default timing of a speaker layout
        assert!(muted[..first] == kept[..first]);
        assert!(muted[to + 32..] == kept[to + 32..]);
        assert!(muted[first..to] != kept[first..to]);
        if channels == 8 {
            assert!(muted[first + 32..to].iter().flatten().all(|v| *v == 0.0));
        }
        if n == 1 {
            // an object is muted from its own burst on, or not at all
            let count = place["muted"]["channels"].as_u64().unwrap() as usize;
            let silenced = |c: &usize| {
                muted[to - 1][*c] == 0.0 && kept[first..to].iter().any(|row| row[*c] != 0.0)
            };
            assert!((1..12).contains(&count), "{place}");
            assert_eq!((0..12).filter(silenced).count(), count);
            for c in (0..12).filter(|c| !silenced(c)) {
                assert!(
                    muted.iter().zip(&kept).all(|(a, b)| a[c] == b[c]),
                    "channel {c}"
                );
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_loss_without_a_burst_is_told_and_changes_neither_a_byte_nor_the_length() {
    let dir = temp("quiet");
    let (stream, byte) = without(1300);
    let path = dir.join("cut.mlp");
    std::fs::write(&path, &stream).unwrap();
    let path = path.to_str().unwrap();
    let of = |name: &str, more: &[&str]| {
        let mut options = vec!["--format", "pcm"];
        options.extend(more);
        decode(&dir, name, path, None, &options)
    };
    let (ran, report, files) = of("mute", &[]);
    let (kept_ran, kept_report, kept) = of("keep", &["--on-burst", "keep"]);
    assert_eq!(files, kept);
    assert_eq!(ran.status.code(), kept_ran.status.code());
    let suspect = &report["delivery"]["suspect"];
    assert_eq!(*suspect, kept_report["delivery"]["suspect"]);
    assert_eq!(suspect["places"][0]["byte_offset"], byte);
    assert_eq!(suspect["muted_samples"], 0);
    assert!(suspect["places"][0]["muted"].is_null());
    assert_eq!(report["delivery"]["length"]["exact"], false);

    // a stream that lost nothing says nothing
    let (ran, report, _) = decode(&dir, "sound", SCENE, None, &["--format", "pcm"]);
    assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
    assert!(report["delivery"].get("suspect").is_none());
    assert!(!stderr(&ran).contains("suspect"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The object metadata goes on through a muted stretch: only the samples
/// differ. A decode of the metadata alone and `verify` find the same place.
#[test]
fn the_metadata_goes_on_and_the_headers_alone_find_the_place() {
    let dir = temp("damf");
    let (stream, byte) = without(14);
    let path = dir.join("cut.mlp");
    std::fs::write(&path, &stream).unwrap();
    let path = path.to_str().unwrap();
    let of = |name: &str, more: &[&str]| {
        let mut options = vec!["--format", "damf"];
        options.extend(more);
        let (_, report, files) = decode(&dir, name, path, None, &options);
        (report, files)
    };
    let (report, mute) = of("mute", &[]);
    let (_, keep) = of("keep", &["--on-burst", "keep"]);
    let differ: Vec<_> = (0..3).filter(|&k| mute[k] != keep[k]).collect();
    // out.atmos, out.atmos.audio, out.atmos.metadata
    assert_eq!((mute.len(), differ), (3, vec![1]));

    let place = &report["delivery"]["suspect"]["places"][0];
    assert_eq!(place["byte_offset"], byte);
    assert!(place["muted"].is_object());
    let (report, _) = of("headers", &["--metadata-only"]);
    let alone = &report["delivery"]["suspect"]["places"][0];
    for field in ["byte_offset", "sample", "samples"] {
        assert_eq!(alone[field], place[field], "{field}");
    }
    assert!(alone.get("muted").is_none());

    let out = oadec(&["verify", path, "--json"], None);
    let checked: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(checked["suspect"]["count"], 1);
    let checked = &checked["suspect"]["places"][0];
    assert_eq!(checked["byte_offset"], byte);
    assert_eq!(checked["samples"], place["samples"]);
    assert!(checked["sample"].is_null());
    let said = String::from_utf8(oadec(&["verify", path], None).stdout).unwrap();
    assert!(said.contains(&format!(
        "suspect: access units are missing right before byte {byte}; "
    )));
    std::fs::remove_dir_all(dir).unwrap();
}

/// `unit` with `change` made to it, and the parity of its header mended.
fn mended(unit: &mut [u8], change: impl FnOnce(&mut [u8])) {
    let was = unit.to_vec();
    change(unit);
    let diff = was.iter().zip(&*unit).fold(0, |d, (a, b)| d ^ a ^ b);
    unit[0] ^= (diff ^ diff << 4) & 0xf0;
}

/// A decode, a decode of the metadata alone and `verify` agree on where a
/// loss is and how far it reaches: none is told of at a restart header, nor
/// for the clock of a unit that does not read; one that does not read is a
/// part of the stretch it is in, and the stretch lasts until every substream
/// has had its restart header.
#[test]
fn every_way_finds_the_same_places() {
    let dir = temp("ways");
    let scene = std::fs::read(SCENE).unwrap();
    let starts = starts(&scene);
    let units: Vec<Vec<u8>> = starts
        .windows(2)
        .map(|at| scene[at[0]..at[1]].to_vec())
        .collect();
    let is_restart = |unit: &&Vec<u8>| unit[4..8] == [0xf8, 0x72, 0x6f, 0xba];
    let restart = 1 + units[1..].iter().position(|u| is_restart(&u)).unwrap();
    let next = restart
        + 1
        + units[restart + 1..]
            .iter()
            .position(|u| is_restart(&u))
            .unwrap();
    assert!(restart > 30);

    let lost = |units: &[Vec<u8>], at: usize| {
        let mut units = units.to_vec();
        units.remove(at);
        units
    };
    // a unit without a major sync has its directory at byte 4
    let mut unread = units.clone();
    mended(&mut unread[20], |unit| {
        (unit[4], unit[5]) = (unit[4] | 0x0f, 0xff)
    });
    let mut astray = unread.clone();
    mended(&mut astray[20], |unit| unit[2] ^= 0x40);
    let mut denied = units.clone();
    let (au, _) = oadec_truehd::AccessUnit::parse(&denied[restart], None).unwrap();
    let directory = au.segments_start - 2 * au.directory.len();
    assert!(!au.directory[0].restart_nonexistent && au.directory.iter().all(|e| !e.extra_word));
    mended(&mut denied[restart], |unit| unit[directory] ^= 0x40);

    let rest = ((restart - 15) * 40) as u64;
    for (name, units, want) in [
        ("restart", lost(&units, restart - 1), None),
        ("sound", lost(&units, 14), Some(rest)),
        // the stream ends in the stretch
        ("end", lost(&units[..restart], 14), Some(rest)),
        ("unread", lost(&unread, 14), Some(rest)),
        ("astray", astray, None),
        (
            "denied",
            lost(&denied, 14),
            Some(rest + ((next - restart) * 40) as u64),
        ),
    ] {
        let path = dir.join(format!("{name}.mlp"));
        std::fs::write(&path, units.concat()).unwrap();
        let path = path.to_str().unwrap();
        let damf = |tag: &str, more: &[&str]| {
            let options = [&["--format", "damf"], more].concat();
            let (_, report, _) = decode(&dir, &format!("{name}-{tag}"), path, None, &options);
            report["delivery"]["suspect"].clone()
        };
        let checked = oadec(&["verify", path, "--json"], None).stdout;
        let checked: Value = serde_json::from_slice(&checked).unwrap();
        for (way, found) in [
            ("decode", damf("whole", &[])),
            ("metadata", damf("headers", &["--metadata-only"])),
            ("verify", checked["suspect"].clone()),
        ] {
            let count = found["count"].as_u64().unwrap_or(0);
            assert_eq!(count, u64::from(want.is_some()), "{name} {way}: {found}");
            let samples = found["places"][0]["samples"].as_u64();
            assert_eq!(samples, want, "{name} {way}: {found}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn every_presentation_and_the_event_log_say_the_same() {
    let dir = temp("every");
    let (stream, byte) = without(14);
    let path = dir.join("cut.mlp");
    std::fs::write(&path, &stream).unwrap();
    let path = path.to_str().unwrap();
    let log = dir.join("log.jsonl");
    let target = dir.join("all.pcm");
    let target = target.to_str().unwrap();
    let out = oadec(
        &[
            "decode",
            path,
            "-p",
            "all",
            "--format",
            "pcm",
            "-o",
            target,
            "--events",
            log.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(7), "{}", stderr(&out));
    let read = |p: &str| std::fs::read(dir.join(format!("all.p{p}.pcm"))).unwrap();
    let all: Vec<_> = ["0", "1", "2", "3"].map(read).into();
    for (p, all) in ["0", "1", "2", "3"].into_iter().zip(&all) {
        let (_, _, one) = decode(
            &dir,
            &format!("one{p}"),
            path,
            None,
            &["--format", "pcm", "-p", p],
        );
        assert_eq!(one[0], *all, "presentation {p}");
    }
    let rows: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows.iter().for_each(|row| held(EVENTS, row));
    let told: Vec<_> = rows
        .iter()
        .filter(|row| row["kind"] == "suspect_samples")
        .collect();
    assert_eq!(told.len(), 4);
    for (p, row) in told.iter().enumerate() {
        assert_eq!(row["member"]["id"], p);
        assert_eq!(row["suspect"]["byte_offset"], byte);
    }
    // the same with a report, which reads the stream as it arrives
    let every = dir.join("told.pcm");
    let out = oadec(
        &[
            "decode",
            path,
            "-p",
            "all",
            "--format",
            "pcm",
            "-o",
            every.to_str().unwrap(),
            "--json",
            "--on-burst",
            "keep",
        ],
        None,
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    held(REPORT, &report);
    assert!(report["delivery"].get("suspect").is_none());
    let kept = std::fs::read(dir.join("told.p2.pcm")).unwrap();
    assert_eq!(kept.len(), all[2].len());
    assert_ne!(kept, all[2]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn on_burst_is_refused_where_it_could_change_nothing() {
    let dir = temp("refused");
    let target = dir.join("out");
    let target = target.to_str().unwrap();
    let joc = "tests/fixtures/authored-scene.ec3";
    for (options, words) in [
        (&[joc, "--format", "wav"][..], "a TrueHD decode"),
        (&[joc, "--format", "damf"], "a TrueHD decode"),
        (&[joc, "--render", "7.1.4"], "a TrueHD decode"),
        (&[joc, "--format", "wav", "--json"], "a TrueHD decode"),
        (&[joc, "--programme", "all"], "--programme all"),
        (
            &[SCENE, "--format", "damf", "--metadata-only"],
            "--metadata-only",
        ),
    ] {
        let mut args = vec!["decode", "-o", target, "--on-burst", "keep"];
        args.extend(options);
        let out = oadec(&args, None);
        assert_eq!(out.status.code(), Some(2), "{options:?}");
        assert!(
            stderr(&out).contains(words),
            "{options:?}: {}",
            stderr(&out)
        );
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}
