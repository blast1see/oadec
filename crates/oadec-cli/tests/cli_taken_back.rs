//! The files a failed run takes back (docs/output.md, *When writing fails*)
//! are the ones it made beside the names of its outputs. A file at such a
//! name that another program holds is none of them: it keeps its bytes, the
//! run says nothing of it, and its last line is that of its error; on every
//! path that takes files back, on threads as on one. One of its own that it
//! cannot remove stays, and is said once, right before the error.
//!
//! The tests hold the files that were there open without letting them be
//! deleted, and have a folder whose files cannot be deleted for those the run
//! makes: both are ways of Windows alone. The build of the tests makes a file
//! whose name holds `fails-to-write` fail to write.
#![cfg(windows)]

use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn eac3_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures")
        .join(name)
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-taken-back-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// `path`, made empty and held open for reading, writing shared and
/// deleting not.
fn hold(path: &Path) -> File {
    std::fs::write(path, b"").unwrap();
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(path)
        .unwrap()
}

/// The streams laid end to end in a file of `dir` named `name`.
fn joined(dir: &Path, name: &str, parts: &[PathBuf]) -> PathBuf {
    let path = dir.join(name);
    let bytes: Vec<u8> = parts
        .iter()
        .flat_map(|p| std::fs::read(p).unwrap())
        .collect();
    std::fs::write(&path, bytes).unwrap();
    path
}

/// A run of `oadec decode` in a directory of its own.
struct Case {
    name: &'static str,
    /// The input, the output named in the run's directory, other options.
    input: PathBuf,
    output: &'static str,
    args: &'static [&'static str],
    /// The files held.
    held: &'static [&'static str],
    /// The files the run makes, by the number in their names, in the order it
    /// tries to remove them.
    made: &'static [usize],
    /// Directories made where the run would make a file.
    walls: &'static [&'static str],
    /// The run is also made on two threads, and says the same.
    threads: bool,
}

/// Runs `case` with `extra` in a fresh directory, which has the held files as
/// they were and no other afterwards: its exit code, and what it said on
/// standard error with the directory written `<D>`.
fn run(case: &Case, extra: &[&str]) -> (Output, String) {
    let dir = temp(&format!("{}{}", case.name, extra.len()));
    for wall in case.walls {
        std::fs::create_dir_all(dir.join(wall).join("inside")).unwrap();
    }
    let held: Vec<File> = case.held.iter().map(|h| hold(&dir.join(h))).collect();
    let output = dir.join(case.output);
    let o = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", s(&case.input), "-o", s(&output)])
        .args(case.args)
        .args(extra)
        .output()
        .expect("run oadec");
    drop(held);
    for h in case.held {
        assert!(dir.join(h).exists(), "{}: {h} was removed", case.name);
    }
    for h in case.held {
        let len = dir.join(h).metadata().unwrap().len();
        assert_eq!(len, 0, "{}: {h} was written", case.name);
    }
    let there = std::fs::read_dir(&dir).unwrap().count();
    let old = case.held.len() + case.walls.len();
    assert_eq!(there, old, "{}: a file was left", case.name);
    let said = String::from_utf8_lossy(&o.stderr).replace(s(&dir), "<D>");
    std::fs::remove_dir_all(&dir).unwrap();
    (o, said)
}

/// The error of the run ends what it says, and no held file is said to be one
/// it could not take back.
#[track_caller]
fn ends_with_the_error(case: &Case, o: &Output, said: &str) {
    assert_eq!(o.status.code(), Some(2), "{}: {said}", case.name);
    let last = said.lines().last().unwrap_or_default();
    assert!(last.starts_with("error: "), "{}: {said}", case.name);
    let taken_back = said.contains("could not be taken back");
    assert!(!taken_back, "{}: {said}", case.name);
}

/// A folder whose files cannot be deleted, until this is dropped.
struct Keeping<'a>(&'a Path);

impl<'a> Keeping<'a> {
    fn files_of(dir: &'a Path) -> Self {
        // to everyone, by the number every Windows has for them: no deleting
        // of what is in the folder, nor of a file made there
        Self::icacls(dir, &["/deny", "*S-1-1-0:(DC)", "*S-1-1-0:(OI)(IO)(DE)"]);
        Self(dir)
    }

    fn icacls(dir: &Path, args: &[&str]) {
        let o = Command::new("icacls").arg(dir).args(args).output();
        let o = o.expect("run icacls");
        assert!(o.status.success(), "{o:?}");
    }
}

impl Drop for Keeping<'_> {
    fn drop(&mut self) {
        // a test that fails already ends on what it failed on: a second panic
        // would take every other test down with it
        if std::thread::panicking() {
            let args = ["/remove:d", "*S-1-1-0"];
            let _ = Command::new("icacls").arg(self.0).args(args).output();
        } else {
            Self::icacls(self.0, &["/remove:d", "*S-1-1-0"]);
        }
    }
}

/// Runs `case` with `extra` where its files stay ([`stays_of`]).
fn run_where_files_stay(case: &Case, extra: &[&str]) -> (Output, String) {
    stays_of(case, &format!("{}-stay{}", case.name, extra.len()), |dir| {
        let mut args = vec!["decode".into(), s(&case.input).into(), "-o".into()];
        args.push(s(&dir.join(case.output)).into());
        args.extend(case.args.iter().chain(extra).map(ToString::to_string));
        args
    })
}

/// Runs `oadec` with the `args` of a folder that keeps every file the run
/// makes: its exit code, and what it said on standard error with the directory
/// written `<D>` and the number of the process left out. The files left are
/// those of [`Case::made`].
fn stays_of(case: &Case, tag: &str, args: impl Fn(&Path) -> Vec<String>) -> (Output, String) {
    let dir = temp(tag);
    for wall in case.walls {
        std::fs::create_dir_all(dir.join(wall).join("inside")).unwrap();
    }
    let keeping = Keeping::files_of(&dir);
    let child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args(&dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let process = format!(".oadec-{}-", child.id());
    let o = child.wait_with_output().unwrap();
    drop(keeping);
    let said = String::from_utf8_lossy(&o.stderr)
        .replace(s(&dir), "<D>")
        .replace(&process, ".oadec-");
    for k in case.made {
        let left = dir.join(format!("{process}{k}.tmp"));
        assert!(left.exists(), "{}: {k} is gone\n{said}", case.name);
    }
    let there = std::fs::read_dir(&dir).unwrap().count();
    let made = case.made.len() + case.walls.len();
    assert_eq!(there, made, "{}: files nothing says\n{said}", case.name);
    std::fs::remove_dir_all(&dir).unwrap();
    (o, said)
}

/// What the run says of a file it made and could not remove, up to the
/// system's reason.
fn not_taken_back(k: usize) -> String {
    format!("warning: <D>\\.oadec-{k}.tmp could not be taken back after the failed write: ")
}

/// The run says every file it could not remove, once and in the order it
/// tried them, right before the error, which ends what it says.
#[track_caller]
fn says_what_stays_before_the_error(case: &Case, o: &Output, said: &str) {
    assert_eq!(o.status.code(), Some(2), "{}: {said}", case.name);
    let lines: Vec<&str> = said.lines().collect();
    let n = case.made.len();
    assert!(lines.len() > n, "{}: {said}", case.name);
    let (warnings, error) = lines[lines.len() - 1 - n..].split_at(n);
    assert!(error[0].starts_with("error: "), "{}: {said}", case.name);
    for (line, &k) in warnings.iter().zip(case.made) {
        let want = not_taken_back(k);
        assert!(line.starts_with(&want), "{}: {k}\n{said}", case.name);
    }
    let all = said.matches("could not be taken back").count();
    assert_eq!(all, n, "{}: {said}", case.name);
}

/// Every one of `cases`, beside files that are held and where its own files
/// stay, on one thread and on two.
fn all_fail_as_they_should(cases: &[Case]) {
    type Run = fn(&Case, &[&str]) -> (Output, String);
    type Check = fn(&Case, &Output, &str);
    let ways: [(Run, Check); 2] = [
        (run, ends_with_the_error),
        (run_where_files_stay, says_what_stays_before_the_error),
    ];
    for case in cases {
        for (run, check) in ways {
            let (o, said) = run(case, &[]);
            check(case, &o, &said);
            if case.threads {
                let (o, on_threads) = run(case, &["--threads", "2"]);
                assert_eq!(o.status.code(), Some(2), "{}", case.name);
                assert_eq!(on_threads, said, "{} on two threads", case.name);
            }
        }
    }
}

/// The PCM outputs: `decode` of one presentation to a file (a write that
/// fails, and a close that fails after the run stopped at a change), its
/// file of each channel, a decode read as it arrives (stop, and split
/// into parts: the part before a part that cannot be made), `-p all`, whose
/// presentation that failed goes before the others, and an E-AC-3 decode.
#[test]
fn a_pcm_output_that_fails_says_only_its_own_files_that_stay() {
    let dir = temp("inputs-pcm");
    let thd = fixture("truehd-51-88k.thd");
    let both = joined(
        &dir,
        "both.thd",
        &[fixture("truehd-20-44k.thd"), thd.clone()],
    );
    let cases = [
        Case {
            name: "error",
            input: thd.clone(),
            output: "a.fails-to-write.wav",
            args: &[],
            held: &["a.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: true,
        },
        Case {
            name: "stop",
            input: both.clone(),
            output: "b.fails-to-write.wav",
            args: &[],
            held: &["b.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: true,
        },
        Case {
            name: "mono",
            input: thd.clone(),
            output: "m.fails-to-write.wav",
            args: &["--split-mono"],
            held: &["m.fails-to-write.L.wav", "m.fails-to-write.C.wav"],
            made: &[0, 1, 2, 3, 4, 5],
            walls: &[],
            threads: true,
        },
        Case {
            name: "parts-stop",
            input: both.clone(),
            output: "c.fails-to-write.wav",
            args: &["--on-layout-change", "stop"],
            held: &["c.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: true,
        },
        Case {
            name: "parts-split",
            input: both.clone(),
            output: "s.wav",
            args: &["--on-layout-change", "split"],
            held: &["s.wav"],
            made: &[0],
            walls: &["s.002.wav"],
            threads: true,
        },
        Case {
            name: "every",
            input: thd.clone(),
            output: "e.fails-to-write.wav",
            args: &["-p", "all"],
            held: &["e.fails-to-write.p0.wav", "e.fails-to-write.p1.wav"],
            made: &[0, 1],
            walls: &[],
            threads: false,
        },
        Case {
            name: "every-second",
            input: thd.clone(),
            output: "e.p1-only.fails-to-write.wav",
            args: &["-p", "all"],
            held: &["e.p1-only.fails-to-write.p0.wav"],
            made: &[1, 0],
            walls: &[],
            threads: false,
        },
        Case {
            name: "every-made",
            input: thd.clone(),
            output: "f.wav",
            args: &["-p", "all"],
            held: &["f.p0.wav"],
            made: &[0],
            walls: &["f.p1.wav"],
            threads: false,
        },
        Case {
            name: "eac3",
            input: eac3_fixture("eac3-71-tones.ec3"),
            output: "h.fails-to-write.wav",
            args: &[],
            held: &["h.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: false,
        },
    ];
    all_fail_as_they_should(&cases);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `-p all` read as it arrives (`--json`): a presentation whose write
/// fails is a decode of its own; the file held under its name keeps its
/// bytes, its own file that stays is said once, and the run exits 2.
#[test]
fn a_member_that_fails_says_only_its_own_file_that_stays() {
    let case = Case {
        name: "every-json",
        input: fixture("truehd-51-88k.thd"),
        output: "g.fails-to-write.wav",
        args: &["-p", "all", "--json"],
        held: &["g.fails-to-write.p0.wav"],
        made: &[0, 1],
        walls: &[],
        threads: false,
    };
    let (o, said) = run(&case, &[]);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(!said.contains("could not be taken back"), "{said}");
    let (o, said) = run_where_files_stay(&case, &[]);
    assert_eq!(o.status.code(), Some(2), "{said}");
    for &k in case.made {
        assert_eq!(said.matches(&not_taken_back(k)).count(), 1, "{said}");
    }
    assert_eq!(said.matches("could not be taken back").count(), 2, "{said}");
}

/// The object outputs: a DAMF set whose audio fails to write, one whose
/// audio file cannot be made (the files made before it), an ADM file, a
/// render, the objects of an E-AC-3 stream, and sets under split (the set
/// before one that cannot be made) and without it (the run stopped where
/// the presentation goes away).
#[test]
fn an_object_output_that_fails_says_only_its_own_files_that_stay() {
    let dir = temp("inputs-objects");
    let scene = fixture("authored-scene.mlp");
    let joc = fixture("authored-scene.ec3");
    let gap = joined(
        &dir,
        "gap.mlp",
        &[scene.clone(), fixture("truehd-20-44k.thd"), scene.clone()],
    );
    let cases = [
        Case {
            name: "damf",
            input: scene.clone(),
            output: "set.fails-to-write",
            args: &["--format", "damf"],
            held: &["set.fails-to-write.atmos"],
            made: &[0, 1, 2],
            walls: &[],
            threads: true,
        },
        Case {
            name: "damf-made",
            input: scene.clone(),
            output: "mk",
            args: &["--format", "damf"],
            held: &["mk.atmos", "mk.atmos.metadata"],
            made: &[0, 1],
            walls: &["mk.atmos.audio"],
            threads: false,
        },
        Case {
            name: "adm",
            input: scene.clone(),
            output: "adm.fails-to-write",
            args: &["--format", "adm"],
            held: &["adm.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: true,
        },
        Case {
            name: "render",
            input: scene.clone(),
            output: "r.fails-to-write.wav",
            args: &["--render", "2.0"],
            held: &["r.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: true,
        },
        Case {
            name: "render-mono-made",
            input: scene.clone(),
            output: "rm.wav",
            args: &["--render", "2.0", "--split-mono"],
            held: &["rm.L.wav"],
            made: &[0],
            walls: &["rm.R.wav"],
            threads: true,
        },
        // whose remarks are held back until the output is open
        Case {
            name: "joc-render-mono-made",
            input: joc.clone(),
            output: "jm.wav",
            args: &[
                "--render",
                "2.0",
                "--split-mono",
                "--threads",
                "2",
                "--aht-coupling-fill",
                "dolby",
            ],
            held: &["jm.L.wav"],
            made: &[0],
            walls: &["jm.R.wav"],
            threads: false,
        },
        Case {
            name: "joc",
            input: joc.clone(),
            output: "j.fails-to-write",
            args: &["--format", "damf"],
            held: &["j.fails-to-write.atmos"],
            made: &[0, 1, 2],
            walls: &[],
            threads: false,
        },
        Case {
            name: "joc-made",
            input: joc.clone(),
            output: "jm",
            args: &["--format", "damf"],
            held: &["jm.atmos"],
            made: &[0, 1],
            walls: &["jm.atmos.audio"],
            threads: false,
        },
        Case {
            name: "joc-render",
            input: joc.clone(),
            output: "jr.fails-to-write.wav",
            args: &["--render", "2.0"],
            held: &["jr.fails-to-write.wav"],
            made: &[0],
            walls: &[],
            threads: false,
        },
        Case {
            name: "sets-split",
            input: gap.clone(),
            output: "os",
            args: &["--format", "damf", "--on-layout-change", "split"],
            held: &["os.atmos"],
            made: &[3, 4, 0, 1, 2],
            walls: &["os.002.atmos.audio"],
            threads: true,
        },
        Case {
            name: "sets-stop",
            input: gap.clone(),
            output: "ot.fails-to-write",
            args: &["--format", "damf"],
            held: &["ot.fails-to-write.atmos"],
            made: &[0, 1, 2],
            walls: &[],
            threads: true,
        },
    ];
    all_fail_as_they_should(&cases);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The files that are no samples: a report, a loss report, the streams of
/// `repair` and `thd-demux`, and the set `atmos-author` writes, whose events
/// alone fill a buffer.
#[test]
fn a_command_that_fails_says_only_its_own_files_that_stay() {
    let dir = temp("inputs-commands");
    let thd = fixture("truehd-51-88k.thd");
    let scene = dir.join("scene.json");
    let events: Vec<String> = (0..400)
        .map(|n| format!(r#"{{"sample": {}, "pos": [0.5, 0.5, 0.0]}}"#, n * 64))
        .collect();
    let text = format!(
        r#"{{"duration_samples": 48000, "objects": [{{"name": "one",
            "signal": {{"kind": "tone", "hz": 440.0, "dbfs": -20.0}},
            "events": [{}]}}]}}"#,
        events.join(", ")
    );
    std::fs::write(&scene, text).unwrap();
    let elsewhere = dir.join("whole");
    let file = |name, made| Case {
        name,
        input: PathBuf::new(),
        output: "",
        args: &[],
        held: &[],
        made,
        walls: &[],
        threads: false,
    };
    let master = fixture("authored-scene.mlp");
    let (bad, good) = ("x.fails-to-write", "y");
    for (case, args) in [
        (
            file("report", &[1]),
            vec!["decode", s(&thd), "-o", s(&elsewhere), "--report", bad],
        ),
        (
            file("loss-report", &[3]),
            vec![
                "decode",
                s(&master),
                "-o",
                s(&elsewhere),
                "--format",
                "damf",
                "--loss-report",
                bad,
            ],
        ),
        (file("repair", &[0]), vec!["repair", s(&thd), "-o", bad]),
        (
            file("thd-demux", &[1, 0]),
            vec!["thd-demux", s(&thd), "-o", bad, "--core", good],
        ),
        (
            file("author", &[0, 1, 2]),
            vec!["atmos-author", s(&scene), "-o", bad],
        ),
    ] {
        let (o, said) = stays_of(&case, case.name, |dir| {
            let named = |arg: &&str| match *arg {
                arg if arg == bad || arg == good => s(&dir.join(arg)).into(),
                arg => arg.to_string(),
            };
            args.iter().map(named).collect()
        });
        says_what_stays_before_the_error(&case, &o, &said);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
