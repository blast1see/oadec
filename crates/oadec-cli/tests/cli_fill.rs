//! `decode --fill-missing` of an E-AC-3 stream as the command gives it, what
//! refuses it, and `verify --expected-seconds`, which is all that can be said
//! of a stream whose frames nothing counts. The fill itself is held to the
//! sound stream in `oadec-engine/tests/fill_missing.rs`, and that of a TrueHD
//! stream in `cli_branches.rs`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use programmes::{Lane, as_programme, eac3_fixture, groups, interleaved, joined};
use serde_json::Value;

#[path = "../../oadec-engine/tests/support/bits.rs"]
#[allow(dead_code, reason = "shared by tests that use other parts of it")]
mod bits;
#[path = "../../oadec-engine/tests/support/carrier.rs"]
#[allow(dead_code, reason = "shared by tests that use other parts of it")]
mod carrier;
#[path = "support/programmes.rs"]
mod programmes;
#[path = "support/schema.rs"]
mod schema;

const SCENE: &str = "tests/fixtures/authored-scene.ec3";
const TRUEHD: &str = "tests/fixtures/authored-scene.mlp";
/// What an object decode says of a counter that jumped.
const JUMP: &str = "1 did not follow the previous one";
const PLAIN: &str = "../oadec-eac3/tests/fixtures/eac3-20-48000.ec3";

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-fill-{tag}-{}", std::process::id()));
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

/// `stream` without its syncframes `gone`; each is a frame group here.
fn without(stream: &[u8], gone: std::ops::Range<usize>) -> Vec<u8> {
    let mut left = Vec::new();
    let mut at = 0;
    for frame in 0.. {
        let Some(head) = stream.get(at..at + 4) else {
            break;
        };
        assert_eq!(head[..2], [0x0B, 0x77]);
        assert_eq!(head[2] >> 6, 0, "one syncframe a group");
        let len = 2 * ((usize::from(head[2] & 7) << 8 | usize::from(head[3])) + 1);
        if !gone.contains(&frame) {
            left.extend_from_slice(&stream[at..at + len]);
        }
        at += len;
    }
    left
}

/// The files of `dir` whose names begin with `name`, without that name.
fn files(dir: &Path, name: &str) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter_map(|path| {
            let rest = path.file_name()?.to_str()?.strip_prefix(name)?.to_string();
            // the root of a set names its files
            (!rest.ends_with(".atmos")).then(|| (rest, std::fs::read(&path).unwrap()))
        })
        .collect();
    files.sort();
    files
}

/// Every delivery writes the same from a file and from a pipe, exits 7 where
/// it filled something, and is as it is without the option where nothing is
/// missing.
#[test]
fn a_joc_stream_is_filled_alike_from_a_file_and_from_a_pipe() {
    let dir = temp("pipe");
    let sound = std::fs::read(SCENE).unwrap();
    let cut = without(&sound, 21..24);
    let path = dir.join("cut.ec3");
    std::fs::write(&path, &cut).unwrap();
    let outputs: &[&[&str]] = &[
        &["--format", "wav"],
        &["--format", "pcm"],
        &["--format", "damf"],
        &["--format", "adm"],
        &["--render", "7.1.4", "--format", "wav"],
        &["--programme", "all", "--format", "wav"],
    ];
    std::thread::scope(|scope| {
        for (n, output) in outputs.iter().enumerate() {
            let (dir, path, cut) = (&dir, &path, &cut);
            scope.spawn(move || {
                let decode = |tag: &str, from: &str, stdin: Option<&[u8]>, fill: bool| {
                    let name = format!("{tag}{n}");
                    // a name without an extension of the format's own
                    let target = dir.join(&name);
                    let mut args = vec!["decode", from, "-o", target.to_str().unwrap()];
                    args.extend(*output);
                    args.extend(fill.then_some("--fill-missing"));
                    let out = oadec(&args, stdin);
                    let said = stderr(&out);
                    let mut files = files(dir, &name);
                    assert!(!files.is_empty(), "{output:?}: {said}");
                    for (_, bytes) in &mut files {
                        // the header of a set names the set
                        assert!(!bytes.is_empty());
                    }
                    (out.status.code().unwrap(), files, said)
                };
                let named = path.to_str().unwrap();
                let from_file = decode("file", named, None, true);
                let from_pipe = decode("pipe", "-", Some(cut), true);
                assert_eq!((from_file.0, from_pipe.0), (7, 7), "{output:?}");
                assert!(from_file.1 == from_pipe.1, "{output:?}");
                for said in [&from_file.2, &from_pipe.2] {
                    assert!(said.contains("missing: 4608 samples"), "{output:?}: {said}");
                    assert!(said.contains("; filled with silence"), "{output:?}: {said}");
                    assert!(
                        said.contains("1 gaps filled with silence"),
                        "{output:?}: {said}"
                    );
                    // the silence takes its counts, so that the matrices of
                    // the group after it go on from the ones before it
                    assert!(!said.contains(JUMP), "{output:?}: {said}");
                }
                let size = |files: &[(String, Vec<u8>)]| {
                    files.iter().map(|file| file.1.len()).max().unwrap()
                };
                let with = decode("with", SCENE, None, true);
                let plain = decode("plain", SCENE, None, false);
                assert_eq!((with.0, plain.0), (0, 0), "{output:?}");
                assert!(with.1 == plain.1, "{output:?}");
                if output[1] != "adm" {
                    // whose metadata share the file with the samples
                    assert_eq!(size(&from_file.1), size(&with.1), "{output:?}");
                }
                let left = decode("left", "-", Some(cut), false);
                assert_eq!(left.0, 0, "{output:?}");
                assert!(!left.2.contains("filled"), "{output:?}: {}", left.2);
                if output[1] == "damf" {
                    assert!(left.2.contains(JUMP), "{}", left.2);
                }
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// The decoder's delay is left out of the beginning alone, and the end of the
/// group before a filled place is where it is without that.
#[test]
fn a_filled_stream_loses_the_delay_at_its_beginning_alone() {
    let dir = temp("delay");
    let cut = without(&std::fs::read(SCENE).unwrap(), 21..24);
    let path = dir.join("cut.ec3");
    std::fs::write(&path, &cut).unwrap();
    let decode = |name: &str, from: &str, stdin: Option<&[u8]>, more: &[&str]| {
        let target = dir.join(name);
        let mut args = vec!["decode", from, "-o", target.to_str().unwrap()];
        args.extend(["--format", "pcm", "--fill-missing", "--json"]);
        args.extend(more);
        let out = oadec(&args, stdin);
        assert_eq!(out.status.code(), Some(7), "{}", stderr(&out));
        let said: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let samples = said["delivery"]["length"]["samples"].as_u64().unwrap();
        (std::fs::read(target).unwrap(), samples)
    };
    let named = path.to_str().unwrap();
    let (whole, samples) = decode("whole", named, None, &[]);
    let row = whole.len() / usize::try_from(samples).unwrap();
    for (name, from, stdin) in [("file", named, None), ("pipe", "-", Some(&cut[..]))] {
        let (less, left) = decode(name, from, stdin, &["--drop-decoder-delay"]);
        assert_eq!(left, samples - 256, "{name}");
        assert!(less == whole[256 * row..], "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What moves or drops a part of the time the option keeps is refused beside
/// it, and so is a tap, which would not be filled, before anything is written.
#[test]
fn options_that_break_the_time_are_refused_beside_the_fill() {
    let dir = temp("refused");
    let target = dir.join("out");
    for args in [
        &["--start", "0.5", "--format", "wav"][..],
        &["--on-error", "stop", "--format", "wav"],
        &["--on-error", "stop", "--format", "damf"],
        &["--metadata-only", "--format", "damf"],
        &["--joc-tap", "tap", "--format", "damf"],
    ] {
        for from in [TRUEHD, "-"] {
            let mut all = vec![
                "decode",
                from,
                "--fill-missing",
                "-o",
                target.to_str().unwrap(),
            ];
            all.extend(args);
            let bytes = std::fs::read(TRUEHD).unwrap();
            let out = oadec(&all, (from == "-").then_some(&bytes));
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
            let said = if args[0] == "--joc-tap" {
                "so it cannot be combined with --fill-missing"
            } else {
                "--fill-missing keeps what follows a missing part in its place in time"
            };
            assert!(stderr(&out).contains(said), "{args:?}: {}", stderr(&out));
        }
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

fn check_schema(document: &str, value: &Value) {
    let root: Value = serde_json::from_str(document).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {value}");
}

/// A place that is left stands in the report and in the log of every output,
/// with why, and one that is filled is what the log says of the exit code.
/// A decode that is not asked to fill says nothing of it, nor does `verify`.
#[test]
fn reports_and_logs_say_why_a_place_is_left() {
    const REPORT: &str = include_str!("../../../docs/schemas/decode-report.schema.json");
    const EVENTS: &str = include_str!("../../../docs/schemas/events.schema.json");
    let dir = temp("reports");
    let scene = std::fs::read(SCENE).unwrap();
    let frames = groups(&scene).len();
    let why = "no frame right after it bears the counter out";
    let outputs: &[&[&str]] = &[
        &["--format", "wav"],
        &["--programme", "all", "--format", "wav"],
        &["--format", "damf"],
        &["--format", "adm"],
        &["--render", "7.1.4", "--format", "wav"],
    ];
    let log_of = |path: &Path| -> Vec<Value> {
        let log = std::fs::read_to_string(path).unwrap();
        log.lines()
            .map(|line| {
                let row = serde_json::from_str(line).unwrap();
                check_schema(EVENTS, &row);
                row
            })
            .collect()
    };
    std::thread::scope(|scope| {
        for (n, output) in outputs.iter().enumerate() {
            let (dir, scene) = (dir.join(n.to_string()), &scene);
            scope.spawn(move || {
                std::fs::create_dir(&dir).unwrap();
                for (gone, code, fill) in [
                    (15..18, 7, true),
                    (frames - 3..frames - 1, 0, true),
                    (15..18, 0, false),
                ] {
                    let case = format!("{output:?}, {gone:?}, {fill}");
                    let unfilled = (fill && code == 0).then_some(why);
                    let judge = |place: &Value| {
                        assert_eq!(place["filled"], code == 7, "{case}: {place}");
                        let said = place.get("unfilled").map(|why| why.as_str().unwrap());
                        assert_eq!(said, unfilled, "{case}: {place}");
                    };
                    let path = dir.join("cut.ec3");
                    std::fs::write(&path, without(scene, gone)).unwrap();
                    let (target, log) = (dir.join("out"), dir.join("log.jsonl"));
                    for way in ["--json", "--report", "log"] {
                        let report = dir.join("report.json");
                        let mut args = vec!["decode", path.to_str().unwrap()];
                        args.extend(["-o", target.to_str().unwrap()]);
                        args.extend(["--events", log.to_str().unwrap()]);
                        args.extend(*output);
                        args.extend(fill.then_some("--fill-missing"));
                        match way {
                            "--json" => args.push(way),
                            "--report" => args.extend([way, report.to_str().unwrap()]),
                            _ => {}
                        }
                        let out = oadec(&args, None);
                        assert_eq!(out.status.code(), Some(code), "{case}: {}", stderr(&out));
                        let rows = log_of(&log);
                        let place = |row: &&Value| row["kind"] == "missing_samples";
                        let told: Vec<&Value> = rows.iter().filter(place).collect();
                        assert_eq!(told.len(), 1, "{case}, {way}");
                        judge(&told[0]["missing"]);
                        let words = told[0]["message"].as_str().unwrap();
                        let end = unfilled.map(|why| format!(", not filled: {why}"));
                        assert_eq!(
                            words.split_once(", not filled").is_some(),
                            end.is_some(),
                            "{case}: {words}"
                        );
                        assert!(words.ends_with(&end.unwrap_or_default()), "{case}: {words}");
                        // why it exits 7, and no other line that says less
                        let faults = rows.iter().filter(|row| row["kind"] == "integrity");
                        let faults: Vec<&str> =
                            faults.map(|row| row["message"].as_str().unwrap()).collect();
                        let expected: &[&str] = match code {
                            7 => &["1 gaps filled with silence"],
                            _ => &[],
                        };
                        assert_eq!(faults, expected, "{case}, {way}");
                        let report: Value = match way {
                            "--json" => serde_json::from_slice(&out.stdout).unwrap(),
                            "--report" => {
                                serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap()
                            }
                            _ => continue,
                        };
                        check_schema(REPORT, &report);
                        // of several members, each has its own
                        let of = report.get("programmes").map_or(&report, |all| &all[0]);
                        let length = &of["delivery"]["length"];
                        assert_eq!(length["missing_count"], 1, "{case}: {report}");
                        judge(&length["missing"][0]);
                    }
                    let out = oadec(&["verify", path.to_str().unwrap(), "--json"], None);
                    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
                    assert_eq!(report["missing"][0]["filled"], false, "{report}");
                    assert!(report["missing"][0].get("unfilled").is_none(), "{report}");
                }
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// Between two groups of a programme lie those of the others, so that they
/// never touch: nothing is filled in a stream of several, and that is said to
/// be why. Each programme alone, taken out of it, is filled.
#[test]
fn a_stream_of_several_programmes_is_not_filled() {
    let dir = temp("programmes");
    let scene = std::fs::read(SCENE).unwrap();
    let cut = groups(&without(&scene, 10..12));
    let other = as_programme(&groups(&eac3_fixture("eac3-20-48000.ec3")), 1);
    let other = other.iter().cycle().take(cut.len()).cloned().collect();
    let both = interleaved(&[Lane::from_start(cut.clone()), Lane::from_start(other)]);
    let why = "; not filled: frames of another programme or other bytes lie there";
    for (bytes, more, filled) in [
        (&both, &[][..], false),
        (&both, &["--programme", "all"][..], false),
        (&joined(&cut), &[][..], true),
    ] {
        let path = dir.join("in.ec3");
        std::fs::write(&path, bytes).unwrap();
        let target = dir.join("out.pcm");
        let mut args = vec!["decode", path.to_str().unwrap(), "--fill-missing"];
        args.extend(["--format", "pcm", "-o", target.to_str().unwrap()]);
        args.extend(more);
        let out = oadec(&args, None);
        let said = stderr(&out);
        assert_eq!(
            out.status.code(),
            Some(if filled { 7 } else { 0 }),
            "{said}"
        );
        let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("missing:")).collect();
        assert_eq!(lines.len(), 1, "{said}");
        assert_eq!(lines[0].ends_with(why), !filled, "{said}");
        assert_eq!(
            lines[0].ends_with("; filled with silence"),
            filled,
            "{said}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Behind a change of the sampling frequency a stream is filled as it is
/// alone, the end of the group before the place with it.
#[test]
fn what_follows_a_change_of_rate_is_filled_as_it_is_alone() {
    let dir = temp("rate");
    let scene = std::fs::read(SCENE).unwrap();
    // the counters of the scene in a stream of another rate
    let counters = carrier::joc_payloads(&scene);
    let plain = groups(&eac3_fixture("eac3-20-44100.ec3"));
    let plain = joined(&plain.iter().cycle().take(20).cloned().collect::<Vec<_>>());
    let later = carrier::with_containers(&plain, |group| {
        let joc = counters[group].as_deref().unwrap();
        Some(carrier::emdf_container(&[(
            oadec_emdf::PAYLOAD_ID_JOC,
            joc,
        )]))
    });
    let later = without(&later.unwrap(), 8..11);
    let first = joined(&groups(&scene)[..20]);
    let decode = |name: &str, bytes: &[u8]| {
        let path = dir.join(format!("{name}.ec3"));
        std::fs::write(&path, bytes).unwrap();
        let target = dir.join(format!("{name}.pcm"));
        let mut args = vec!["decode", path.to_str().unwrap(), "--fill-missing"];
        args.extend(["--on-layout-change", "split", "--format", "pcm"]);
        args.extend(["-o", target.to_str().unwrap()]);
        let out = oadec(&args, None);
        assert_eq!(out.status.code(), Some(7), "{}", stderr(&out));
        assert!(
            stderr(&out).contains("; filled with silence"),
            "{}",
            stderr(&out)
        );
    };
    decode("both", &[&first[..], &later].concat());
    decode("alone", &later);
    let part = std::fs::read(dir.join("both.002.pcm")).unwrap();
    assert!(!part.is_empty());
    assert!(part == std::fs::read(dir.join("alone.pcm")).unwrap());

    // a length that is expected of both is short in samples of the last
    let path = dir.join("both.ec3");
    let verify = |more: &[&str]| -> Value {
        let out = oadec(
            &[&["verify", path.to_str().unwrap(), "--json"], more].concat(),
            None,
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let samples = verify(&[])["samples"].as_u64().unwrap() - 20 * 1536;
    let seconds = f64::from(20 * 1536) / 48_000.0 + samples as f64 / 44_100.0 + 1.0;
    let report = verify(&["--expected-seconds", &seconds.to_string()]);
    assert_eq!(report["expected_length"]["short_by_samples"], 44_100);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The frames of a stream without JOC are counted by nothing: what is missing
/// shows against a length that is given alone, and changes no exit code.
#[test]
fn a_length_that_is_expected_is_held_against_the_stream() {
    let sound = std::fs::read(PLAIN).unwrap();
    let cut = without(&sound, 2..4);
    let verify = |bytes: &[u8], more: &[&str]| {
        let mut args = vec!["verify", "-"];
        args.extend(more);
        let out = oadec(&args, Some(bytes));
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    };
    let json = |bytes: &[u8], more: &[&str]| -> Value {
        serde_json::from_str(&verify(bytes, &[&["--json"], more].concat())).unwrap()
    };
    let samples = json(&sound, &[])["samples"].as_u64().unwrap();
    let seconds = (samples as f64 / 48_000.0).to_string();
    let expected = ["--expected-seconds", &seconds];
    for (bytes, short, said) in [
        (&sound, 0, "as long as the stream"),
        (&cut, 3072, "3072 samples more than the stream has"),
        (
            &[&sound[..], &sound[..]].concat(),
            -(samples as i64),
            "samples fewer than the stream has",
        ),
    ] {
        let report = json(bytes, &expected);
        assert_eq!(report["expected_length"]["short_by_samples"], short);
        assert_eq!(
            report["expected_length"]["seconds"]
                .as_f64()
                .unwrap()
                .to_string(),
            seconds
        );
        assert_eq!(report["missing_count"], 0);
        let text = verify(bytes, &expected);
        let line = text
            .lines()
            .find(|line| line.starts_with("Expected:"))
            .unwrap();
        assert!(line.contains(said), "{line}");
        // and nothing of it where it is not asked for
        assert!(json(bytes, &[]).get("expected_length").is_none());
        assert!(!verify(bytes, &[]).contains("Expected:"));
    }
    let bytes = std::fs::read(TRUEHD).unwrap();
    let out = oadec(&["verify", "-", "--expected-seconds", "2"], Some(&bytes));
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--expected-seconds is for an AC-3 or E-AC-3 stream"));
    // below the seconds of the stream by its own zero, and by the most
    for (seconds, said) in [("-0.0", 0.0), ("1e9", 1e9)] {
        let report = json(&sound, &[&format!("--expected-seconds={seconds}")]);
        let length = &report["expected_length"];
        assert_eq!(length["seconds"].to_string(), format!("{said:?}"));
        let short = (said * 48_000.0) as i64 - samples as i64;
        assert_eq!(length["short_by_samples"], short);
    }
    for wrong in ["-1", "nan", "inf", "long", "1.1e9", "1e300"] {
        let option = format!("--expected-seconds={wrong}");
        assert_eq!(
            oadec(&["verify", PLAIN, &option], None).status.code(),
            Some(2)
        );
    }
}
