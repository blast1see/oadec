use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

#[path = "support/isf.rs"]
mod isf;
#[path = "support/schema.rs"]
mod schema;

const PCM: &str = "tests/fixtures/truehd-20-44k.thd";
const OBJECTS: &str = "tests/fixtures/authored-scene.mlp";
const JOC: &str = "tests/fixtures/authored-scene.ec3";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "oadec-events-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn cli(args: &[&str]) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_oadec"));
    cli.current_dir(env!("CARGO_MANIFEST_DIR")).args(args);
    cli
}

fn run(args: &[&str]) -> Output {
    cli(args).output().unwrap()
}

fn check_schema(document: &str, value: &Value) {
    let root: Value = serde_json::from_str(document).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {value}");
}

fn records(bytes: &[u8], code: i32) -> Vec<Value> {
    assert_eq!(bytes.last(), Some(&b'\n'));
    assert!(!bytes.contains(&b'\r'));
    let rows: Vec<Value> = std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            check_schema(
                include_str!("../../../docs/schemas/events.schema.json"),
                &record,
            );
            record
        })
        .collect();
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["seq"], i + 1);
    }
    assert_eq!(rows[0]["type"], "start");
    assert_eq!(rows.last().unwrap()["type"], "finish");
    assert_eq!(rows.last().unwrap()["exit_code"], code);
    assert_eq!(rows.iter().filter(|r| r["type"] == "finish").count(), 1);
    rows
}

fn status(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn fixture_bytes(file: &str) -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
}

#[test]
fn file_decode_reports_typed_faults_and_clipping_with_or_without_a_report() {
    let dir = Dir::new();
    let file = dir.0.join("audio.wav");
    let input = dir.0.join("trailing.thd");
    let mut bytes = fixture_bytes(PCM);
    bytes.extend_from_slice(&[1; 23]);
    fs::write(&input, bytes).unwrap();
    let log = dir.0.join("events.jsonl");
    let arg = ["decode", path(&input), "-o", path(&file)];
    let reference = run(&arg);
    let reference_wave = fs::read(&file).unwrap();
    let logged = run(&[&arg[..], &["--events", path(&log)]].concat());
    status(&logged, 7);
    assert_eq!(logged.stdout, reference.stdout);
    assert_eq!(fs::read(&file).unwrap(), reference_wave);
    let stable_remarks = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|line| !line.starts_with("speed:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        stable_remarks(&logged.stderr),
        stable_remarks(&reference.stderr)
    );
    let mut reference_warnings = None;
    for extra in [&[][..], &["--json"][..], &["-p", "all"][..]] {
        let o = run(&[&arg[..], &["--events", path(&log)], extra].concat());
        status(&o, 7);
        let rows = records(&fs::read(&log).unwrap(), 7);
        assert!(
            rows.iter()
                .any(|r| r["kind"] == "sync.trailing_bytes" && r["severity"] == "error")
        );
        if extra == ["-p", "all"] {
            assert!(rows.iter().any(|r| r["kind"] == "sync.trailing_bytes"
                && r["member"]["kind"] == "presentation"
                && r["member"]["id"] == 0));
        }
        if extra != ["-p", "all"] {
            let warnings: Vec<_> = rows
                .iter()
                .filter(|r| r["type"] == "warning")
                .map(|r| (&r["kind"], &r["severity"], &r["message"]))
                .map(|(kind, severity, text)| (kind.clone(), severity.clone(), text.clone()))
                .collect();
            if let Some(reference) = &reference_warnings {
                assert_eq!(&warnings, reference);
            } else {
                reference_warnings = Some(warnings);
            }
        }
    }
    let input = dir.0.join("loud.ac3");
    let (mut layout, mut frames) = oadec_synth::ac3_recipe::AC3_RECIPES[0].make();
    layout.frame_size_code = 36;
    for block in frames.iter_mut().flatten() {
        for channel in &mut block.channels {
            if let Some(exponents) = &mut channel.exponents {
                exponents.fill(0);
            }
            channel.mantissas.fill(i16::MAX);
        }
        if let Some(offsets) = &mut block.offsets {
            offsets.coarse = 16;
        }
    }
    fs::write(
        &input,
        oadec_synth::ac3::write_ac3(&layout, &frames).unwrap().bytes,
    )
    .unwrap();
    for extra in [&[][..], &["--json"][..], &["--programme", "all"][..]] {
        let args = [
            "decode",
            path(&input),
            "-o",
            path(&file),
            "--sample-format",
            "s24",
            "--events",
            path(&log),
        ];
        let o = run(&[&args[..], extra].concat());
        status(&o, 0);
        let rows = records(&fs::read(&log).unwrap(), 0);
        let clipping = rows
            .iter()
            .find(|r| r["kind"] == "clipping")
            .expect("clipping event");
        assert_eq!(clipping["severity"], "warning");
        if extra == ["--programme", "all"] {
            assert_eq!(clipping["member"]["id"], 0);
            assert_eq!(clipping["member"]["kind"], "programme");
        }
    }
}

#[test]
fn redirected_standard_files_are_protected() {
    let dir = Dir::new();
    let input = dir.0.join("input.thd");
    let output = dir.0.join("sample.raw");
    let source = fixture_bytes(PCM);
    fs::write(&input, &source).unwrap();
    fs::write(&output, b"keep").unwrap();
    let out = cli(&["verify", "-", "--events", path(&input)])
        .stdin(fs::File::open(&input).unwrap())
        .output()
        .unwrap();
    status(&out, 2);
    assert_eq!(fs::read(&input).unwrap(), source);
    let out = cli(&[
        "decode",
        PCM,
        "-o",
        "-",
        "--format",
        "pcm",
        "--events",
        path(&output),
    ])
    .stdout(fs::File::options().write(true).open(&output).unwrap())
    .output()
    .unwrap();
    status(&out, 2);
    assert_eq!(fs::read(&output).unwrap(), b"keep");
    let out = cli(&["verify", path(&input), "--events", "-"])
        .stdout(fs::File::options().write(true).open(&input).unwrap())
        .output()
        .unwrap();
    status(&out, 2);
    assert_eq!(fs::read(&input).unwrap(), source);
}

#[test]
#[cfg(windows)]
fn a_new_event_file_cannot_be_the_default_data_stream_of_an_output() {
    let dir = Dir::new();
    let output = dir.0.join("samples.wav");
    let alias = format!("{}::$DATA", path(&output));
    let out = run(&["decode", PCM, "-o", path(&output), "--events", &alias]);
    status(&out, 2);
    assert!(!output.exists());
    fs::write(&output, b"preserved").unwrap();
    status(
        &run(&["decode", PCM, "-o", path(&output), "--events", &alias]),
        2,
    );
    assert_eq!(fs::read(&output).unwrap(), b"preserved");
}

#[test]
#[cfg(windows)]
fn an_administrative_share_cannot_alias_a_new_output() {
    let dir = Dir::new();
    let name = path(&dir.0);
    let Some((drive, tail)) = name.split_once(":\\") else {
        return;
    };
    let share = PathBuf::from(format!(r"\\localhost\{drive}$\{tail}"));
    if !share.is_dir() {
        return;
    }
    let output = dir.0.join("samples.wav");
    let alias = share.join("samples.wav");
    let out = run(&["decode", PCM, "-o", path(&output), "--events", path(&alias)]);
    status(&out, 2);
    assert!(!output.exists());
}

#[test]
fn layout_warnings_are_bounded_with_one_omission_record() {
    let dir = Dir::new();
    let input = dir.0.join("alternating.ec3");
    let mut data = fixture_bytes("../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3");
    data.extend(fixture_bytes(
        "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3",
    ));
    fs::write(&input, data.repeat(30)).unwrap();
    let output = dir.0.join("fixed.wav");
    let o = run(&[
        "decode",
        path(&input),
        "-o",
        path(&output),
        "--on-layout-change",
        "fixed",
        "--events",
        "-",
    ]);
    let code = o.status.code().unwrap();
    let rows = records(&o.stdout, code);
    assert_eq!(
        rows.iter().filter(|r| r["kind"] == "layout_change").count(),
        20
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r["kind"] == "warnings_omitted" && r["omitted_kind"] == "layout_change")
            .count(),
        1
    );
}

#[test]
fn object_reports_count_piped_metadata_and_use_the_written_rate() {
    let dir = Dir::new();
    let base = dir.0.join("objects");
    let source = fixture_bytes(OBJECTS);
    let mut child = cli(&[
        "decode",
        "-",
        "--format",
        "damf",
        "--metadata-only",
        "-o",
        path(&base),
        "--json",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.take().unwrap().write_all(&source).unwrap();
    let out = child.wait_with_output().unwrap();
    status(&out, 0);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["bytes"], source.len());
    let input = dir.0.join("rate-change.thd");
    fs::write(&input, [source, fixture_bytes(PCM)].concat()).unwrap();
    let out = run(&[
        "decode",
        path(&input),
        "--format",
        "damf",
        "--on-layout-change",
        "split",
        "-o",
        path(&base),
        "--json",
    ]);
    let report: Value = serde_json::from_slice(&out.stdout).expect("the written set has a report");
    assert_eq!(report["output"]["rate"], 48_000);
    assert_eq!(report["object_output"]["sets"][0]["rate"], 48_000);
    assert_eq!(
        report["object_output"]["sets"][0]["samples"],
        report["samples"]
    );
}

#[test]
fn receiver_and_member_failures_are_structured() {
    let dir = Dir::new();
    let log = dir.0.join("events.jsonl");
    let mut child = cli(&["decode", OBJECTS, "-o", "-", "--events", path(&log)])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    status(&out, 141);
    assert!(
        records(&fs::read(&log).unwrap(), 141)
            .iter()
            .any(|r| r["kind"] == "receiver_closed")
    );

    let base = dir.0.join("audio.wav");
    fs::create_dir(dir.0.join("audio.g0.wav")).unwrap();
    let o = run(&[
        "decode",
        JOC,
        "-o",
        path(&base),
        "--programme",
        "all",
        "--events",
        path(&log),
    ]);
    status(&o, 2);
    let rows = records(&fs::read(&log).unwrap(), 2);
    assert!(rows.iter().any(|r| r["kind"] == "member_failed"
        && r["member"]["id"] == 0
        && r["member"]["kind"] == "programme"));
    fs::create_dir(dir.0.join("audio.p0.wav")).unwrap();
    let o = run(&[
        "decode",
        PCM,
        "-o",
        path(&base),
        "-p",
        "all",
        "--events",
        path(&log),
    ]);
    status(&o, 2);
    let rows = records(&fs::read(&log).unwrap(), 2);
    assert!(rows.iter().any(|r| r["kind"] == "member_failed"
        && r["member"]["id"] == 0
        && r["member"]["kind"] == "presentation"));
}

#[test]
fn verify_reports_progress_and_errors() {
    let out = run(&["verify", PCM, "--events", "-"]);
    status(&out, 0);
    let rows = records(&out.stdout, 0);
    let progress: Vec<_> = rows.iter().filter(|r| r["type"] == "progress").collect();
    assert_eq!(progress.iter().filter(|r| r["final"] == true).count(), 1);
    let size = fs::metadata(Path::new(env!("CARGO_MANIFEST_DIR")).join(PCM))
        .unwrap()
        .len();
    assert_eq!(progress.last().unwrap()["bytes"], size);
    assert_eq!(progress.last().unwrap()["total"], size);
    assert_eq!(rows[0]["input"], PCM);

    let missing = if cfg!(windows) {
        "absent-ç音.thd"
    } else {
        "absent-ç音\n\t.thd"
    };
    let out = run(&["verify", missing, "--events", "-"]);
    status(&out, 2);
    let rows = records(&out.stdout, 2);
    assert_eq!(rows[0]["input"], missing);
    assert_eq!(rows[1]["type"], "error");
    assert_eq!(rows[1]["kind"], "io");
    assert!(rows[1]["chain"][0].as_str().unwrap().contains(missing));
}

#[test]
fn stdin_never_has_a_total() {
    let source = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(PCM)).unwrap();
    let mut child = cli(&["verify", "-", "--events", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&source).unwrap();
    let out = child.wait_with_output().unwrap();
    status(&out, 0);
    let rows = records(&out.stdout, 0);
    assert_eq!(rows[0]["input"], "-");
    let progress: Vec<_> = rows.iter().filter(|r| r["type"] == "progress").collect();
    assert!(progress.iter().all(|r| r.get("total").is_none()));
    assert_eq!(progress.last().unwrap()["bytes"], source.len());
}

#[test]
fn faults_and_declared_loss_keep_their_exit_codes() {
    let dir = Dir::new();
    let faulty = dir.0.join("faulty.thd");
    let mut source = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(PCM)).unwrap();
    source.extend_from_slice(&[1; 23]);
    fs::write(&faulty, source).unwrap();
    let out = run(&["verify", path(&faulty), "--events", "-"]);
    status(&out, 7);
    let rows = records(&out.stdout, 7);
    assert!(
        rows.iter()
            .any(|r| r["type"] == "warning" && r["kind"] != "integrity")
    );

    let isf_stream = dir.0.join("isf.thd");
    isf::write_isf_stream(&isf_stream);
    let base = dir.0.join("isf");
    let out = run(&[
        "decode",
        path(&isf_stream),
        "--format",
        "damf",
        "--isf",
        "drop",
        "-o",
        path(&base),
        "--events",
        "-",
    ]);
    status(&out, 4);
    assert!(
        records(&out.stdout, 4)
            .iter()
            .any(|r| r["type"] == "warning" && r["kind"] != "declared_loss")
    );
}

#[test]
fn conflicts_leave_all_destinations_untouched() {
    let dir = Dir::new();
    let input = dir.0.join("input.thd");
    let output = dir.0.join("output.wav");
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(PCM), &input).unwrap();
    let before = fs::read(&input).unwrap();
    let member = dir.0.join("output.p0.wav");
    for (args, untouched) in [
        (vec!["-o", "-", "--events", "-"], None),
        (
            vec!["-o", path(&output), "--report", "-", "--events", "-"],
            None,
        ),
        (vec!["-o", path(&output), "--json", "--events", "-"], None),
        (vec!["-o", path(&output), "--events", path(&input)], None),
        (vec!["-o", path(&output), "--events", path(&output)], None),
        (
            vec![
                "-o",
                path(&output),
                "--report",
                path(&output),
                "--events",
                path(&output),
            ],
            None,
        ),
        (
            vec!["-o", path(&output), "-p", "all", "--events", path(&member)],
            Some(&member),
        ),
    ] {
        let mut command = vec!["decode", path(&input)];
        command.extend(args);
        let out = run(&command);
        status(&out, 2);
        assert!(out.stdout.is_empty());
        assert!(!output.exists());
        assert!(untouched.is_none_or(|p| !p.exists()));
    }
    for (original, name) in [(&input, "input-hardlink"), (&output, "output-hardlink")] {
        if !original.exists() {
            fs::write(original, b"preserved").unwrap();
        }
        let alias = dir.0.join(name);
        fs::hard_link(original, &alias).unwrap();
        let out = run(&[
            "decode",
            path(&input),
            "-o",
            path(&output),
            "--events",
            path(&alias),
        ]);
        status(&out, 2);
    }
    let alias = dir.0.join("output-symlink");
    #[cfg(unix)]
    let symlink = std::os::unix::fs::symlink(&output, &alias);
    #[cfg(windows)]
    let symlink = std::os::windows::fs::symlink_file(&output, &alias);
    #[cfg(any(unix, windows))]
    if symlink.is_ok() {
        status(
            &run(&[
                "decode",
                path(&input),
                "-o",
                path(&output),
                "--events",
                path(&alias),
            ]),
            2,
        );
    }
    assert_eq!(fs::read(input).unwrap(), before);
    assert_eq!(fs::read(output).unwrap(), b"preserved");
}

#[test]
fn a_closed_events_pipe_fails_after_the_decode() {
    let dir = Dir::new();
    let output = dir.0.join("audio.wav");
    let source = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(PCM)).unwrap();
    let mut child = cli(&["decode", "-", "-o", path(&output), "--events", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(&source).unwrap();
    let out = child.wait_with_output().unwrap();
    status(&out, 2);
    assert!(output.metadata().unwrap().len() > 44);
    assert_eq!(
        String::from_utf8_lossy(&out.stderr)
            .matches("error: writing --events:")
            .count(),
        1
    );
}

#[test]
fn every_presentation_has_one_main_walk() {
    let dir = Dir::new();
    let output = dir.0.join("audio.wav");
    let out = run(&[
        "decode",
        OBJECTS,
        "-p",
        "all",
        "-o",
        path(&output),
        "--events",
        "-",
    ]);
    status(&out, 0);
    let rows = records(&out.stdout, 0);
    assert_eq!(
        rows.iter()
            .filter(|r| r["type"] == "progress" && r["final"] == true)
            .count(),
        1
    );
    assert!(dir.0.join("audio.p3.wav").is_file());
}

#[test]
fn a_report_to_stdout_is_only_json_and_protects_render_paths() {
    let dir = Dir::new();
    let base = dir.0.join("render.wav");
    let alias = dir.0.join("render.L.wav");
    let args = [
        "decode",
        OBJECTS,
        "-o",
        path(&base),
        "--render",
        "5.1",
        "--split-mono",
        "--report",
    ];
    let out = run(&[&args[..], &[path(&alias)]].concat());
    status(&out, 2);
    assert!(!alias.exists());
    assert!(out.stdout.is_empty());
    let out = run(&[&args[..], &["-"]].concat());
    status(&out, 0);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    check_schema(
        include_str!("../../../docs/schemas/decode-report.schema.json"),
        &report,
    );
    assert_eq!(report["object_output"]["render_layout"], "5.1");
    assert_eq!(report["parts"].as_array().unwrap().len(), 6);
    assert!(alias.is_file());
}

#[test]
fn legacy_sample_reports_follow_the_decode_schema() {
    let dir = Dir::new();
    let output = dir.0.join("audio.wav");
    let out = run(&["decode", PCM, "-o", path(&output), "--json"]);
    status(&out, 0);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    check_schema(
        include_str!("../../../docs/schemas/decode-report.schema.json"),
        &report,
    );
    assert!(report.get("object_output").is_none());
}

#[test]
fn reports_describe_the_files_written_without_changing_them() {
    for input in [OBJECTS, JOC] {
        for (kind, options, suffixes) in [
            (
                "damf",
                vec!["--format", "damf"],
                vec![".atmos", ".atmos.metadata", ".atmos.audio"],
            ),
            ("adm", vec!["--format", "adm"], vec![".wav"]),
            (
                "adm",
                vec!["--format", "adm", "--adm-interpolation", "real"],
                vec![".wav"],
            ),
            ("render", vec!["--render", "5.1"], vec![""]),
            (
                "damf",
                vec!["--format", "damf", "--metadata-only"],
                vec![".atmos", ".atmos.metadata"],
            ),
        ] {
            let dir = Dir::new();
            let base = dir.0.join("audio");
            let report = dir.0.join("report.json");
            let log = dir.0.join("events.jsonl");
            let mut args = vec!["decode", input, "-o", path(&base)];
            args.extend(options);
            let reference = run(&args);
            let code = reference.status.code().unwrap();
            assert!(
                matches!(code, 0 | 4 | 7),
                "{}",
                String::from_utf8_lossy(&reference.stderr)
            );
            let files: Vec<_> = suffixes
                .iter()
                .map(|s| format!("{}{s}", path(&base)))
                .collect();
            let before: Vec<_> = files.iter().map(|p| fs::read(p).unwrap()).collect();
            args.extend(["--json", "--report", path(&report), "--events", path(&log)]);
            let out = run(&args);
            status(&out, code);
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            check_schema(
                include_str!("../../../docs/schemas/decode-report.schema.json"),
                &data,
            );
            assert_eq!(
                data,
                serde_json::from_slice::<Value>(&fs::read(&report).unwrap()).unwrap()
            );
            assert_eq!(data["object_output"]["target"], kind);
            if kind == "adm" {
                assert_eq!(
                    data["object_output"]["adm_profile"],
                    if args.contains(&"real") {
                        "outside_profile"
                    } else {
                        "dolby_atmos"
                    }
                );
            }
            assert_eq!(
                data["object_output"]["audio_written"],
                !args.contains(&"--metadata-only")
            );
            assert_eq!(data["parts"].as_array().unwrap().len(), files.len());
            assert_eq!(data["exit_code"], code);
            records(&fs::read(log).unwrap(), code);
            for (file, bytes) in files.iter().zip(before) {
                assert_eq!(fs::read(file).unwrap(), bytes, "{file}");
            }
        }
    }
}

/// Every finding a rule counts is in the log or in its omission record, by
/// whatever path the stream is read and however few are listed.
#[test]
fn findings_not_listed_are_counted_in_the_log() {
    let dir = Dir::new();
    let input = dir.0.join("damaged.thd");
    let mut bytes = fixture_bytes(PCM).repeat(6);
    for at in (900..bytes.len()).step_by(400) {
        bytes[at] ^= 0x5a;
    }
    fs::write(&input, bytes).unwrap();
    let counted = run(&["verify", path(&input), "--json"]);
    let counted: Value = serde_json::from_slice(&counted.stdout).unwrap();
    let counts: Vec<(String, u64)> = counted["diagnostics"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert!(counts.iter().any(|(_, n)| *n > 20), "{counts:?}");
    let log = dir.0.join("events.jsonl");
    let out = dir.0.join("audio.wav");
    let report = dir.0.join("report.json");
    let decode = ["decode", path(&input), "-o", path(&out)];
    for (args, member) in [
        (vec!["verify", path(&input)], false),
        (vec!["verify", path(&input), "--max-per-rule", "1"], false),
        (vec!["verify", path(&input), "--max-per-rule", "0"], false),
        (decode.to_vec(), false),
        ([&decode[..], &["--report", path(&report)]].concat(), false),
        ([&decode[..], &["-p", "all"]].concat(), true),
    ] {
        let o = run(&[&args[..], &["--events", path(&log)]].concat());
        let rows = records(&fs::read(&log).unwrap(), o.status.code().unwrap());
        for (rule, count) in &counts {
            let mine = |r: &&Value| !member || r["member"]["id"] == 0;
            let written = rows
                .iter()
                .filter(|r| r["kind"] == rule.as_str())
                .filter(mine)
                .count() as u64;
            let omitted: u64 = rows
                .iter()
                .filter(|r| r["omitted_kind"] == rule.as_str())
                .filter(mine)
                .map(|r| r["omitted"].as_u64().unwrap())
                .sum();
            assert!(written <= 20);
            assert_eq!(written + omitted, *count, "{rule}: {args:?}");
        }
    }
}

#[test]
fn a_redirected_event_log_takes_generated_outputs_and_no_other_stream() {
    let dir = Dir::new();
    let log = dir.0.join("events.jsonl");
    let out = dir.0.join("audio.wav");
    let args = ["decode", PCM, "-o", path(&out), "--split-mono", "--events"];
    let o = cli(&[&args[..], &["-"]].concat())
        .stdout(fs::File::create(&log).unwrap())
        .output()
        .unwrap();
    status(&o, 0);
    records(&fs::read(&log).unwrap(), 0);

    fs::write(&log, b"keep").unwrap();
    let o = cli(&["verify", PCM, "--events", path(&log)])
        .stderr(fs::File::options().append(true).open(&log).unwrap())
        .output()
        .unwrap();
    status(&o, 2);
    assert!(fs::read(&log).unwrap().starts_with(b"keep"));
}

#[test]
fn an_object_report_goes_into_the_folder_the_run_makes() {
    let dir = Dir::new();
    for (input, format) in [(OBJECTS, "TrueHD"), (JOC, "E-AC-3")] {
        let new = dir.0.join(format);
        let report = new.join("report.json");
        let o = run(&[
            "decode",
            input,
            "--format",
            "damf",
            "-o",
            path(&new.join("film")),
            "--report",
            path(&report),
        ]);
        status(&o, 0);
        let report: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        check_schema(
            include_str!("../../../docs/schemas/decode-report.schema.json"),
            &report,
        );
        assert_eq!(report["format"], format);
    }
}

#[test]
#[cfg(windows)]
fn an_object_report_cannot_replace_the_audio_under_another_name() {
    let dir = Dir::new();
    for (k, asked) in [&["--format", "adm"][..], &["--render", "5.1"][..]]
        .iter()
        .enumerate()
    {
        let wave = dir.0.join(format!("film{k}.wav"));
        let base = if k == 0 {
            dir.0.join("film0")
        } else {
            wave.clone()
        };
        let alias = format!("{}::$DATA", path(&wave));
        let args = ["decode", OBJECTS, "-o", path(&base), "--report", &alias];
        let o = run(&[&args[..], asked].concat());
        status(&o, 2);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(said.contains("the file is also"), "{said}");
        let magic = fs::read(&wave).unwrap();
        assert!(
            magic.starts_with(b"RIFF") || magic.starts_with(b"RF64") || magic.starts_with(b"BW64"),
            "the audio was replaced"
        );
    }
}
