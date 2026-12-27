//! A file a failed write takes back that cannot be removed (docs/output.md,
//! *When writing fails*): the run says it on standard error, a line for
//! each such file, right before the line of its error, and exits 2 as the
//! failure does; on every path that takes files back, on threads as on one.
//!
//! The library hands the lines over with the error; the command says them
//! (round 12, P5). A file here cannot be removed because the test holds it
//! open without letting it be deleted, which only Windows refuses a removal
//! for; the build of the tests makes a file whose name holds
//! `fails-to-write` fail to write.
#![cfg(windows)]

use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
/// deleting not: a run that writes it in place cannot remove it.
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
    /// The files held, in the order the run tries to remove them.
    held: &'static [&'static str],
    /// Directories made where the run would make a file.
    walls: &'static [&'static str],
    /// The run is also made on two threads, and says the same.
    threads: bool,
}

impl Case {
    /// The output is written beside its name (docs/output.md, *When output
    /// files open*): the held files are not the run's to take back.
    fn is_staged(&self) -> bool {
        !self.args.contains(&"damf") && !self.args.contains(&"adm")
    }
}

/// Runs `case` with `extra` in a fresh directory: its exit code, what it
/// said on standard error with the directory written `<D>`, and whether
/// every held file is still there.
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
    if case.is_staged() {
        for h in case.held {
            let len = dir.join(h).metadata().unwrap().len();
            assert_eq!(len, 0, "{}: {h} was written", case.name);
        }
        let there = std::fs::read_dir(&dir).unwrap().count();
        let old = case.held.len() + case.walls.len();
        assert_eq!(there, old, "{}: a file was left", case.name);
    }
    let said = String::from_utf8_lossy(&o.stderr).replace(s(&dir), "<D>");
    std::fs::remove_dir_all(&dir).unwrap();
    (o, said)
}

/// What the run says before its error: a line for each held file it could
/// not take back, in order, right before the line of the error, which ends
/// what it says.
#[track_caller]
fn said_before_the_error(case: &Case, o: &Output, said: &str) {
    assert_eq!(o.status.code(), Some(2), "{}: {said}", case.name);
    let lines: Vec<&str> = said.lines().collect();
    let n = if case.is_staged() { 0 } else { case.held.len() };
    assert!(lines.len() > n, "{}: {said}", case.name);
    let (warnings, error) = lines[lines.len() - 1 - n..].split_at(n);
    assert!(error[0].starts_with("error: "), "{}: {said}", case.name);
    for (line, h) in warnings.iter().zip(case.held) {
        let want = format!("warning: <D>\\{h} could not be taken back after the failed write: ");
        assert!(line.starts_with(&want), "{}: {line}\n{said}", case.name);
    }
    assert_eq!(
        said.matches("could not be taken back").count(),
        n,
        "{}: {said}",
        case.name
    );
}

/// The PCM outputs: `decode` of one presentation to a file (a write that
/// fails, and a close that fails after the run stopped at a change), its
/// file of each channel, a decode read as it arrives (stop, and split
/// into parts: the part before a part that cannot be made), `-p all`, and
/// an E-AC-3 decode. All are written beside their names, so that the files
/// held there keep their bytes and there is nothing to say of them.
#[test]
fn a_pcm_output_that_fails_leaves_a_held_file_and_says_its_error() {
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
            walls: &[],
            threads: true,
        },
        Case {
            name: "stop",
            input: both.clone(),
            output: "b.fails-to-write.wav",
            args: &[],
            held: &["b.fails-to-write.wav"],
            walls: &[],
            threads: true,
        },
        Case {
            name: "mono",
            input: thd.clone(),
            output: "m.fails-to-write.wav",
            args: &["--split-mono"],
            held: &["m.fails-to-write.L.wav", "m.fails-to-write.C.wav"],
            walls: &[],
            threads: true,
        },
        Case {
            name: "parts-stop",
            input: both.clone(),
            output: "c.fails-to-write.wav",
            args: &["--on-layout-change", "stop"],
            held: &["c.fails-to-write.wav"],
            walls: &[],
            threads: true,
        },
        Case {
            name: "parts-split",
            input: both.clone(),
            output: "s.wav",
            args: &["--on-layout-change", "split"],
            held: &["s.wav"],
            walls: &["s.002.wav"],
            threads: true,
        },
        Case {
            name: "every",
            input: thd.clone(),
            output: "e.fails-to-write.wav",
            args: &["-p", "all"],
            held: &["e.fails-to-write.p0.wav", "e.fails-to-write.p1.wav"],
            walls: &[],
            threads: false,
        },
        Case {
            name: "every-made",
            input: thd.clone(),
            output: "f.wav",
            args: &["-p", "all"],
            held: &["f.p0.wav"],
            walls: &["f.p1.wav"],
            threads: false,
        },
        Case {
            name: "eac3",
            input: eac3_fixture("eac3-71-tones.ec3"),
            output: "h.fails-to-write.wav",
            args: &[],
            held: &["h.fails-to-write.wav"],
            walls: &[],
            threads: false,
        },
    ];
    for case in &cases {
        let (o, said) = run(case, &[]);
        said_before_the_error(case, &o, &said);
        if case.threads {
            let (o, on_threads) = run(case, &["--threads", "2"]);
            assert_eq!(o.status.code(), Some(2), "{}", case.name);
            assert_eq!(on_threads, said, "{} on two threads", case.name);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `-p all` read as it arrives (`--json`): a presentation whose write
/// fails is a decode of its own; the file held under its name keeps its
/// bytes, and the run exits 2.
#[test]
fn a_member_that_fails_leaves_a_held_file() {
    let case = Case {
        name: "every-json",
        input: fixture("truehd-51-88k.thd"),
        output: "g.fails-to-write.wav",
        args: &["-p", "all", "--json"],
        held: &["g.fails-to-write.p0.wav"],
        walls: &[],
        threads: false,
    };
    let (o, said) = run(&case, &[]);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(!said.contains("could not be taken back"), "{said}");
}

/// The object outputs: a DAMF set whose audio fails to write, one whose
/// audio file cannot be made (the files made before it), an ADM file, a
/// render, the objects of an E-AC-3 stream, and sets under split (the set
/// before one that cannot be made) and without it (the run stopped where
/// the presentation goes away).
#[test]
fn an_object_output_says_what_it_could_not_take_back_before_its_error() {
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
            walls: &[],
            threads: true,
        },
        Case {
            name: "damf-made",
            input: scene.clone(),
            output: "mk",
            args: &["--format", "damf"],
            held: &["mk.atmos", "mk.atmos.metadata"],
            walls: &["mk.atmos.audio"],
            threads: false,
        },
        Case {
            name: "adm",
            input: scene.clone(),
            output: "adm.fails-to-write",
            args: &["--format", "adm"],
            held: &["adm.fails-to-write.wav"],
            walls: &[],
            threads: true,
        },
        Case {
            name: "render",
            input: scene.clone(),
            output: "r.fails-to-write.wav",
            args: &["--render", "2.0"],
            held: &["r.fails-to-write.wav"],
            walls: &[],
            threads: true,
        },
        Case {
            name: "joc",
            input: joc.clone(),
            output: "j.fails-to-write",
            args: &["--format", "damf"],
            held: &["j.fails-to-write.atmos"],
            walls: &[],
            threads: false,
        },
        Case {
            name: "joc-made",
            input: joc.clone(),
            output: "jm",
            args: &["--format", "damf"],
            held: &["jm.atmos"],
            walls: &["jm.atmos.audio"],
            threads: false,
        },
        Case {
            name: "joc-render",
            input: joc.clone(),
            output: "jr.fails-to-write.wav",
            args: &["--render", "2.0"],
            held: &["jr.fails-to-write.wav"],
            walls: &[],
            threads: false,
        },
        Case {
            name: "sets-split",
            input: gap.clone(),
            output: "os",
            args: &["--format", "damf", "--on-layout-change", "split"],
            held: &["os.atmos"],
            walls: &["os.002.atmos.audio"],
            threads: true,
        },
        Case {
            name: "sets-stop",
            input: gap.clone(),
            output: "ot.fails-to-write",
            args: &["--format", "damf"],
            held: &["ot.fails-to-write.atmos"],
            walls: &[],
            threads: true,
        },
    ];
    for case in &cases {
        let (o, said) = run(case, &[]);
        said_before_the_error(case, &o, &said);
        if case.threads {
            let (o, on_threads) = run(case, &["--threads", "2"]);
            assert_eq!(o.status.code(), Some(2), "{}", case.name);
            assert_eq!(on_threads, said, "{} on two threads", case.name);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
