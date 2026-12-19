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
