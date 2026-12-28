//! `decode --threads N`: the same files, the same words on stderr and the
//! same exit code as without it, whatever is decoded and wherever it comes
//! from and goes; and refused where a decode has no such threads.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .to_str()
        .unwrap()
        .to_string()
}

/// Runs `oadec` with `input` on standard input.
fn oadec(args: &[&str], input: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut to = child.stdin.take().unwrap();
    let input = input.map(<[u8]>::to_vec);
    let writer = std::thread::spawn(move || {
        if let Some(input) = input {
            // a run that refuses its options reads nothing
            let _ = to.write_all(&input);
        }
    });
    let out = child.wait_with_output().expect("run oadec");
    writer.join().unwrap();
    out
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-threads-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What is said on stderr but the line of the time it took.
fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|line| !line.starts_with("speed:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The files under `dir`, by name, and `dir` left empty.
fn taken(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, bytes)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn every_decode_is_the_same_on_threads() {
    let dir = temp("same");
    let out = dir.join("out");
    let out = out.to_str().unwrap();
    let file = fixture("authored-scene.mlp");
    let whole = std::fs::read(&file).unwrap();
    let mut damaged = whole.clone();
    for at in [40_000, 90_001, 200_002] {
        damaged[at] ^= 0x41;
    }
    let damaged_file =
        std::env::temp_dir().join(format!("oadec-threads-{}.mlp", std::process::id()));
    std::fs::write(&damaged_file, &damaged).unwrap();
    let damaged_file = damaged_file.to_str().unwrap();
    let decodes: [&[&str]; 9] = [
        &["-p", "3", "--format", "wav"],
        &["-p", "0", "--format", "pcm"],
        &["--format", "caf", "--split-mono"],
        &["-p", "3", "--start", "0.5", "--keep-duplicates"],
        &["-p", "3", "--on-layout-change", "split"],
        &["--format", "damf"],
        &["--format", "adm"],
        &["--format", "damf", "--on-layout-change", "split"],
        &["--render", "5.1"],
    ];
    for (bytes, file) in [(&whole, file.as_str()), (&damaged, damaged_file)] {
        for options in decodes {
            for piped in [false, true] {
                let run = |threads: &[&str]| {
                    let mut args = vec!["decode", if piped { "-" } else { file }];
                    args.extend_from_slice(options);
                    args.extend_from_slice(&["-o", out]);
                    args.extend_from_slice(threads);
                    let ran = oadec(&args, piped.then_some(bytes));
                    (ran.status.code(), said(&ran), taken(&dir))
                };
                let alone = run(&[]);
                assert!(!alone.2.is_empty(), "{options:?}: {}", alone.1);
                for threads in ["1", "2", "3", "16"] {
                    let on = run(&["--threads", threads]);
                    let what = format!("{options:?}, piped {piped}, --threads {threads}");
                    assert_eq!((alone.0, &alone.1), (on.0, &on.1), "{what}");
                    assert!(alone.2 == on.2, "{what}: the files differ");
                }
            }
        }
    }
    let _ = std::fs::remove_file(damaged_file);
    let _ = std::fs::remove_dir_all(dir);
}

/// The samples on standard output, as the stream arrives.
#[test]
fn standard_output_is_the_same_on_threads() {
    let whole = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let args = ["decode", "-", "-p", "3", "--format", "pcm", "-o", "-"];
    let alone = oadec(&args, Some(&whole));
    assert!(!alone.stdout.is_empty());
    let on = oadec(&[&args[..], &["--threads", "3"]].concat(), Some(&whole));
    assert!(alone.stdout == on.stdout);
    assert_eq!(said(&alone), said(&on));
    assert_eq!(alone.status.code(), on.status.code());
}

/// One command line serves a batch of streams of every kind: on an E-AC-3
/// stream `--threads` changes neither what is written nor the exit code, and
/// a line says that it does nothing.
#[test]
fn threads_change_nothing_for_an_e_ac_3_stream_and_say_so() {
    let dir = temp("nothing");
    let out = dir.join("out.wav");
    let out = out.to_str().unwrap();
    let ec3 = fixture("authored-scene.ec3");
    let ec3_bytes = std::fs::read(&ec3).unwrap();
    let cases: [&[&str]; 6] = [
        &[&ec3],
        &[&ec3, "--format", "damf"],
        &[&ec3, "--render", "7.1.4"],
        &[&ec3, "--json"],
        &["-"],
        &[&ec3, "--programme", "all"],
    ];
    for options in cases {
        let [alone, on] = [&[][..], &["--threads", "2"]].map(|threads| {
            let args = [&["decode"][..], options, &["-o", out], threads].concat();
            let ran = oadec(&args, (options[0] == "-").then_some(&ec3_bytes));
            assert_eq!(ran.status.code(), Some(0), "{options:?}: {}", said(&ran));
            let files = taken(&dir);
            assert!(!files.is_empty(), "{options:?}");
            let line = said(&ran)
                .matches("threads: --threads changes nothing here")
                .count();
            (files, line)
        });
        assert_eq!((alone.1, on.1), (0, 1), "{options:?}");
        assert!(alone.0 == on.0, "{options:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn threads_are_refused_where_they_do_nothing() {
    let dir = temp("refused");
    let out = dir.join("out.wav");
    let out = out.to_str().unwrap();
    let thd = fixture("authored-scene.mlp");
    let cases: [(&[&str], &str); 2] = [
        (
            &[&thd, "-p", "all"],
            "-p all decodes every presentation in one pass",
        ),
        (
            &[&thd, "-p", "all", "--json"],
            "-p all decodes every presentation in one pass",
        ),
    ];
    for (options, words) in cases {
        let args = [&["decode"][..], options, &["-o", out, "--threads", "2"]].concat();
        let ran = oadec(&args, None);
        assert_eq!(ran.status.code(), Some(2), "{options:?}: {}", said(&ran));
        assert!(said(&ran).contains(words), "{options:?}: {}", said(&ran));
        assert!(taken(&dir).is_empty(), "{options:?}: something was written");
    }
    // a run that is refused does not say what changes nothing in it
    for file in [&thd, "no-such-file.ec3"] {
        let every = [
            "decode",
            file,
            "--programme",
            "all",
            "--joc-compat",
            "dolby",
        ];
        let ran = oadec(&[&every[..], &["-o", out, "--threads", "2"]].concat(), None);
        assert_eq!(ran.status.code(), Some(2), "{file}: {}", said(&ran));
        assert!(
            !said(&ran).contains("changes nothing here"),
            "{}",
            said(&ran)
        );
    }
    for threads in ["0", "17", "-1", "two"] {
        let ran = oadec(&["decode", &thd, "-o", out, "--threads", threads], None);
        assert_eq!(ran.status.code(), Some(2), "{threads}");
        assert!(taken(&dir).is_empty(), "{threads}: something was written");
    }
    let _ = std::fs::remove_dir_all(dir);
}
