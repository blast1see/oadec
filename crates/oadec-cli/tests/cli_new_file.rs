//! The file that was at the name of an output is there, byte for byte, until
//! a whole one takes its place (docs/output.md, *When output files open*):
//! the commands that write a stream, and the reports of a decode.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const OLD: &[u8] = b"an earlier output";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-new-file-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .output()
        .expect("run oadec")
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The commands that write a stream of the AC-3 family, and their options.
const REWRITES: [&[&str]; 3] = [
    &["repair"],
    &["eac3-joc-config", "--dmx-config", "3"],
    &["eac3-joc-offset", "--offset-ts-bits", "4"],
];

fn rewrite(command: &[&str], input: &Path, out: &Path) -> Output {
    let mut args = vec![command[0], s(input), "-o", s(out)];
    args.extend(&command[1..]);
    oadec(&args)
}

/// A stream each command takes gives the file its name; one it refuses, or
/// cannot find, leaves the old file and nothing beside it.
#[test]
fn r19_p1_a_rewrite_that_fails_leaves_the_old_file() {
    let dir = temp("rewrite");
    let out = dir.join("out.ec3");
    let zeros = dir.join("zeros.bin");
    std::fs::write(&zeros, [0; 4096]).unwrap();
    let mut commands = REWRITES.to_vec();
    // no frame of the scene uses coupling, so this one refuses it too
    commands.push(&["eac3-ecpl-inject"]);
    for command in &commands {
        for input in [zeros.clone(), dir.join("missing.ec3")] {
            std::fs::write(&out, OLD).unwrap();
            let o = rewrite(command, &input, &out);
            let said = String::from_utf8_lossy(&o.stderr).into_owned();
            let kept = std::fs::read(&out).unwrap() == OLD;
            // a file of no frame is rewritten by some of them to one of none
            assert!(kept || o.status.success(), "{command:?} {input:?}: {said}");
            assert_eq!(names(&dir), ["out.ec3", "zeros.bin"], "{command:?}");
        }
    }
    let scene = fixture("authored-scene.ec3");
    std::fs::write(&out, OLD).unwrap();
    let o = rewrite(&["eac3-joc-config", "--dmx-config", "1"], &scene, &out);
    assert_eq!(o.status.code(), Some(2), "a refusal in the first frame");
    assert_eq!(std::fs::read(&out).unwrap(), OLD);
    let o = rewrite(&["eac3-ecpl-inject"], &scene, &out);
    if o.status.code() == Some(2) {
        assert_eq!(std::fs::read(&out).unwrap(), OLD);
    }
    for command in REWRITES {
        std::fs::write(&out, OLD).unwrap();
        let o = rewrite(command, &scene, &out);
        assert!(o.status.success(), "{command:?}");
        assert_ne!(std::fs::read(&out).unwrap(), OLD, "{command:?}");
        assert_eq!(names(&dir), ["out.ec3", "zeros.bin"], "{command:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The rewrite of a stream that ends inside a frame lacks that frame and is
/// partial; a repair copies the cut frame too, and is whole.
#[test]
fn r19_p1_a_rewrite_of_a_cut_stream_is_partial() {
    let dir = temp("cut-rewrite");
    let mut stream = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    stream.truncate(stream.len() - 100);
    let input = dir.join("cut.ec3");
    std::fs::write(&input, &stream).unwrap();
    let out = dir.join("out.ec3");
    let partial = dir.join("out.partial.ec3");
    for command in REWRITES {
        std::fs::write(&out, OLD).unwrap();
        let _ = std::fs::remove_file(&partial);
        let o = rewrite(command, &input, &out);
        assert!(o.status.success(), "{command:?}");
        let said = String::from_utf8_lossy(&o.stderr);
        if command == ["repair"] {
            assert_eq!(std::fs::read(&out).unwrap().len(), stream.len());
            assert!(!partial.exists(), "{said}");
        } else {
            assert_eq!(std::fs::read(&out).unwrap(), OLD, "{command:?}");
            assert!(partial.exists(), "{command:?}: {said}");
            assert!(said.contains("out.partial.ec3"), "{said}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The input is no output of these commands, and keeps its bytes.
#[test]
fn r19_p1_a_rewrite_onto_its_input_is_refused() {
    let dir = temp("onto-input");
    let scene = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let dump = std::fs::read(fixture("truehd-51-88k.thd")).unwrap();
    let input = dir.join("in.bin");
    let mut commands = REWRITES.to_vec();
    commands.push(&["eac3-ecpl-inject"]);
    commands.push(&["thd-demux"]);
    for command in commands {
        let stream = if command == ["thd-demux"] {
            &dump
        } else {
            &scene
        };
        std::fs::write(&input, stream).unwrap();
        let o = rewrite(command, &input, &input);
        assert_eq!(o.status.code(), Some(2), "{command:?}");
        assert!(std::fs::read(&input).unwrap() == *stream, "{command:?}");
        assert_eq!(names(&dir), ["in.bin"], "{command:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `thd-demux` on what holds no TrueHD leaves both old files; on a dump that
/// is whole it replaces both, and on one cut inside a unit neither.
#[test]
fn r19_p1_a_demux_replaces_its_files_only_with_whole_ones() {
    let dir = temp("demux");
    let (thd, core) = (dir.join("out.thd"), dir.join("core.ac3"));
    let input = dir.join("dump.bin");
    let stream = std::fs::read(fixture("truehd-51-88k.thd")).unwrap();
    let mut padded = stream.clone();
    padded.extend([0; 64]);
    for (bytes, code, whole, partial) in [
        (&[1, 2, 3][..], 2, false, false),
        (&stream, 0, true, false),
        (&padded, 0, true, false),
        (&stream[..stream.len() - 5], 0, false, true),
        (&stream[..stream.len() - 40], 0, false, true),
    ] {
        std::fs::write(&input, bytes).unwrap();
        std::fs::write(&thd, OLD).unwrap();
        std::fs::write(&core, OLD).unwrap();
        let o = oadec(&["thd-demux", s(&input), "-o", s(&thd), "--core", s(&core)]);
        let at = format!(
            "{} bytes: {}",
            bytes.len(),
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(o.status.code(), Some(code), "{at}");
        assert_eq!(std::fs::read(&thd).unwrap() != OLD, whole, "{at}");
        assert_eq!(std::fs::read(&core).unwrap() != OLD, whole, "{at}");
        for name in ["out.partial.thd", "core.partial.ac3"] {
            assert_eq!(dir.join(name).exists(), partial, "{at}");
            assert_eq!(at.contains(name), partial, "{at}");
            let _ = std::fs::remove_file(dir.join(name));
        }
        assert_eq!(names(&dir), ["core.ac3", "dump.bin", "out.thd"], "{at}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A report whose name is held open without being let go of leaves the old
/// report as it was and keeps the new one beside it.
#[cfg(windows)]
#[test]
fn r19_p1_a_report_held_open_keeps_its_bytes() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let dir = temp("held-report");
    let report = dir.join("report.json");
    std::fs::write(&report, OLD).unwrap();
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&report)
        .unwrap();
    let input = fixture("truehd-51-88k.thd");
    let o = oadec(&["decode", s(&input), "-o", "NUL", "--report", s(&report)]);
    drop(hold);
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(said.contains("report.partial.json"), "{said}");
    assert_eq!(std::fs::read(&report).unwrap(), OLD);
    let kept = std::fs::read_to_string(dir.join("report.partial.json")).unwrap();
    assert!(kept.contains("\"exit_code\""), "{kept}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The ways a decode writes samples: the stream, the output's name and the
/// options. Between them they go through every writer of samples.
const ROUTES: [(&str, &str, &[&str]); 15] = [
    ("truehd-51-88k.thd", "o.wav", &[]),
    ("truehd-51-88k.thd", "o.caf", &["--format", "caf"]),
    ("truehd-51-88k.thd", "o.w64", &["--format", "w64"]),
    ("truehd-51-88k.thd", "o", &["--format", "pcm"]),
    ("truehd-51-88k.thd", "o.wav", &["--json"]),
    ("truehd-51-88k.thd", "o.wav", &["--split-mono"]),
    ("truehd-51-88k.thd", "o", &["--split-mono", "--json"]),
    (
        "truehd-51-88k.thd",
        "o.wav",
        &["--on-layout-change", "split"],
    ),
    ("truehd-51-88k.thd", "o.wav", &["-p", "all"]),
    ("truehd-51-88k.thd", "o.wav", &["-p", "all", "--json"]),
    ("authored-scene.ec3", "o.wav", &[]),
    (
        "authored-scene.ec3",
        "o.wav",
        &["--split-mono", "--on-layout-change", "stop"],
    ),
    ("authored-scene.ec3", "o.wav", &["--programme", "all"]),
    ("authored-scene.mlp", "o.wav", &["--render", "2.0"]),
    (
        "authored-scene.mlp",
        "o.wav",
        &["--render", "5.1", "--split-mono"],
    ),
];

/// `oadec decode` of `input`, from its file or through a pipe.
fn decode(input: &Path, piped: bool, out: &Path, options: &[&str]) -> Output {
    let from = if piped { "-" } else { s(input) };
    let mut command = Command::new(env!("CARGO_BIN_EXE_oadec"));
    command.args(["decode", from, "-o", s(out)]).args(options);
    if !piped {
        return command.output().expect("run oadec");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().unwrap();
    let bytes = std::fs::read(input).unwrap();
    // a run that ends before it has read everything closes the pipe
    let feeding = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let output = child.wait_with_output().expect("run oadec");
    feeding.join().unwrap();
    output
}

/// `name` with `.partial` before its extension, as a user reads the rule.
/// `asked` is the name of the output: where it has no extension, neither
/// has a file that is named after it.
fn partial(asked: &str, name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if asked.contains('.') => format!("{stem}.partial.{ext}"),
        _ => format!("{name}.partial"),
    }
}

/// Every file of `dir` with its bytes.
fn files(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    names(dir)
        .into_iter()
        .map(|n| (n.clone(), std::fs::read(dir.join(n)).unwrap()))
        .collect()
}

/// The names `route` gives its files, and the bytes of them.
fn whole(tag: &str, route: (&str, &str, &[&str])) -> std::collections::BTreeMap<String, Vec<u8>> {
    let (stream, name, options) = route;
    let dir = temp(&format!("{tag}-whole"));
    let o = decode(&fixture(stream), false, &dir.join(name), options);
    assert!(
        matches!(o.status.code(), Some(0 | 7)),
        "{route:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let made = files(&dir);
    assert!(!made.is_empty(), "{route:?}");
    std::fs::remove_dir_all(&dir).unwrap();
    made
}

/// Runs `check` for every route side by side, each in its own folder.
fn every_route(check: impl Fn(usize, (&str, &str, &[&str])) + Sync) {
    std::thread::scope(|scope| {
        for (k, route) in ROUTES.into_iter().enumerate() {
            let check = &check;
            scope.spawn(move || check(k, route));
        }
    });
}

/// A stream that ends inside a unit gives partial files, every one of the
/// output, and one that ends where a unit does gives whole ones; a file and
/// a pipe of the same bytes give the same names, bytes and exit code.
#[test]
fn r19_p1_a_cut_input_gives_partial_files_from_a_file_and_from_a_pipe() {
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("cut{k}"), route);
        let dir = temp(&format!("cut{k}"));
        let input = dir.join("input.bin");
        let bytes = std::fs::read(fixture(stream)).unwrap();
        for off in [0, 1, 7] {
            std::fs::write(&input, &bytes[..bytes.len() - off]).unwrap();
            let mut first = None;
            for piped in [false, true] {
                let at = format!("{route:?} cut by {off}, piped {piped}");
                let to = dir.join("to");
                std::fs::create_dir(&to).unwrap();
                for old in made.keys() {
                    std::fs::write(to.join(old), OLD).unwrap();
                }
                let o = decode(&input, piped, &to.join(name), options);
                let said = String::from_utf8_lossy(&o.stderr).into_owned();
                let there = files(&to);
                if off == 0 {
                    assert!(there == made, "{at}: {said}");
                } else {
                    assert_eq!(there.len(), 2 * made.len(), "{at}: {said}");
                    for old in made.keys() {
                        assert_eq!(there[old], OLD, "{at}");
                        let partial = partial(name, old);
                        assert!(there[&partial].len() > 1000, "{at}: {partial}");
                        assert!(said.contains(&partial), "{at}: {said}");
                    }
                }
                let got = (o.status.code(), there);
                match &first {
                    None => first = Some(got),
                    Some(first) => assert!(*first == got, "{at}: {said}"),
                }
                std::fs::remove_dir_all(&to).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// A run killed in the middle of the stream leaves the old files, and beside
/// them only the files it was writing.
#[test]
fn r19_p1_a_run_that_is_killed_leaves_the_old_files() {
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("kill{k}"), route);
        let dir = temp(&format!("kill{k}"));
        for old in made.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "-", "-o", s(&dir.join(name))])
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run oadec");
        let bytes = std::fs::read(fixture(stream)).unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // more than is held of the head of a stream, and then nothing: the
        // run waits for the rest with its files open. A route that reads a
        // pipe whole first has none open yet, and is killed as it reads.
        for _ in 0..(3 << 20) / bytes.len() + 1 {
            stdin.write_all(&bytes).unwrap();
        }
        let began = std::time::Instant::now();
        while names(&dir).len() == made.len() && began.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        for (name, bytes) in files(&dir) {
            if made.contains_key(&name) {
                assert_eq!(bytes, OLD, "{route:?}: {name}");
            } else {
                assert!(name.starts_with(".oadec-"), "{route:?}: {name}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// A write that fails leaves the old files and nothing beside them: the
/// build of the tests makes a file whose name holds `fails-to-write` fail.
#[test]
fn r19_p1_a_write_that_fails_leaves_the_old_files() {
    every_route(|k, route| {
        let (stream, name, options) = route;
        let dir = temp(&format!("fails{k}"));
        let name = name.replacen('o', "o.fails-to-write", 1);
        let named = |n: &str| n.replacen('o', "o.fails-to-write", 1);
        // a name without an extension has one now, so the labels go before it
        let made: Vec<String> = whole(&format!("fails{k}"), route)
            .keys()
            .map(|n| named(n))
            .collect();
        for old in &made {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let o = decode(&fixture(stream), false, &dir.join(&name), options);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(2), "{route:?}: {said}");
        let there = files(&dir);
        assert_eq!(there.len(), made.len(), "{route:?}: {:?}", there.keys());
        assert!(there.values().all(|b| b == OLD), "{route:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// A file held open by another program keeps its bytes, and what was decoded
/// is whole beside it. Of the members of a run the others take their names;
/// the files of one output stay together.
#[cfg(windows)]
#[test]
fn r19_p1_a_name_that_is_held_keeps_its_file_and_the_decode_is_beside_it() {
    use std::os::windows::fs::OpenOptionsExt as _;
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("held{k}"), route);
        let dir = temp(&format!("held{k}"));
        for old in made.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let held = made.keys().next_back().unwrap();
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(dir.join(held))
            .unwrap();
        let o = decode(&fixture(stream), false, &dir.join(name), options);
        drop(hold);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        // `--json` tells the failure of a member in its report
        assert_eq!(o.status.code(), Some(2), "{route:?}: {said}");
        let there = files(&dir);
        let members = options.contains(&"all");
        for (old, bytes) in &made {
            let partial = partial(name, old);
            if members && old != held {
                assert!(there[old] == *bytes, "{route:?}: {old}");
                assert!(!there.contains_key(&partial), "{route:?}: {old}");
            } else {
                assert_eq!(there[old], OLD, "{route:?}: {old}");
                assert!(there[&partial] == *bytes, "{route:?}: {partial}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// Where the layout of a stream changes and the decode stops, what came
/// before is partial; where every part is followed, all are whole. A decode
/// that stops at a unit it cannot decode is partial too, and one that
/// conceals it is whole.
#[test]
fn r19_p1_a_decode_that_stops_before_the_end_is_partial() {
    let dir = temp("stops");
    let both = dir.join("both.thd");
    let mut bytes = std::fs::read(fixture("truehd-20-44k.thd")).unwrap();
    bytes.extend(std::fs::read(fixture("truehd-51-88k.thd")).unwrap());
    std::fs::write(&both, &bytes).unwrap();
    let damaged = dir.join("damaged.thd");
    let mut bytes = std::fs::read(fixture("truehd-51-88k.thd")).unwrap();
    let middle = bytes.len() / 2;
    for b in &mut bytes[middle..middle + 40] {
        *b ^= 0x5A;
    }
    std::fs::write(&damaged, &bytes).unwrap();
    let to = dir.join("to");
    for (input, options, code, kept, why) in [
        (&both, &[][..], 7, "o.partial.wav", "layout"),
        (&both, &["--json"], 7, "o.partial.wav", "layout"),
        (&both, &["-p", "all"], 7, "o.p0.partial.wav", "layout"),
        (
            &both,
            &["-p", "all", "--json"],
            7,
            "o.p0.partial.wav",
            "layout",
        ),
        (&both, &["--on-layout-change", "split"], 0, "", ""),
        (
            &damaged,
            &["--on-error", "stop"],
            2,
            "o.partial.wav",
            "go on",
        ),
        (
            &damaged,
            &["--on-error", "stop", "--json"],
            2,
            "o.partial.wav",
            "go on",
        ),
        (&damaged, &[], 7, "", ""),
    ] {
        std::fs::create_dir(&to).unwrap();
        for old in ["o.wav", "o.p0.wav"] {
            std::fs::write(to.join(old), OLD).unwrap();
        }
        let o = decode(input, false, &to.join("o.wav"), options);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        let at = format!("{input:?} {options:?}: {said}");
        assert_eq!(o.status.code(), Some(code), "{at}");
        let there = files(&to);
        if kept.is_empty() {
            assert_ne!(there["o.wav"], OLD, "{at}");
            assert!(there.keys().all(|n| !n.contains("partial")), "{at}");
        } else {
            assert_eq!(there["o.wav"], OLD, "{at}");
            assert_eq!(there["o.p0.wav"], OLD, "{at}");
            assert!(there[kept].len() > 1000, "{at}");
            let warned = |l: &str| l.starts_with("warning: ") && l.contains(why);
            assert!(said.lines().any(|l| warned(l) && l.contains(kept)), "{at}");
        }
        std::fs::remove_dir_all(&to).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Input that holds no stream leaves the old files and nothing beside them.
#[test]
fn r19_p1_an_input_that_is_no_stream_leaves_the_old_file() {
    every_route(|k, route| {
        let (_, name, options) = route;
        let made = whole(&format!("none{k}"), route);
        let dir = temp(&format!("none{k}"));
        let input = dir.join("zeros.bin");
        std::fs::write(&input, [0; 9000]).unwrap();
        for old in made.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let before = files(&dir);
        for piped in [false, true] {
            let o = decode(&input, piped, &dir.join(name), options);
            assert_eq!(o.status.code(), Some(2), "{route:?}");
            assert!(files(&dir) == before, "{route:?}: {:?}", names(&dir));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// A stream damaged in its middle and whole at its end is decoded to its
/// full length, and every file takes its name.
#[test]
fn r19_p1_a_damaged_input_gives_whole_files() {
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("damaged{k}"), route);
        let dir = temp(&format!("damaged{k}"));
        let input = temp(&format!("damaged{k}-in")).join("in.bin");
        let mut bytes = std::fs::read(fixture(stream)).unwrap();
        let middle = bytes.len() / 2;
        for b in &mut bytes[middle..middle + 40] {
            *b ^= 0x5A;
        }
        std::fs::write(&input, &bytes).unwrap();
        for old in made.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let o = decode(&input, false, &dir.join(name), options);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(7), "{route:?}: {said}");
        let there = files(&dir);
        assert!(there.keys().eq(made.keys()), "{route:?}: {:?}", names(&dir));
        for (name, bytes) in &there {
            assert_eq!(bytes.len(), made[name].len(), "{route:?}: {name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(input.parent().unwrap()).unwrap();
    });
}

/// The other writers of whole files: the arguments before the input and
/// after it, the input, and the names of their outputs, each after its
/// option.
type Writer = (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static [(&'static str, &'static str)],
);
const NOWHERE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
const WRITERS: [Writer; 6] = [
    ("repair", &[], "authored-scene.ec3", &[("-o", "o.ec3")]),
    (
        "eac3-joc-config",
        &["--dmx-config", "3"],
        "authored-scene.ec3",
        &[("-o", "o.ec3")],
    ),
    (
        "eac3-joc-offset",
        &["--offset-ts-bits", "4"],
        "authored-scene.ec3",
        &[("-o", "o.ec3")],
    ),
    (
        "eac3-ecpl-inject",
        &[],
        "../../../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3",
        &[("-o", "o.ec3")],
    ),
    (
        "thd-demux",
        &[],
        "truehd-51-88k.thd",
        &[("-o", "o.thd"), ("--core", "o.ac3")],
    ),
    (
        "decode",
        &["-o", NOWHERE],
        "truehd-51-88k.thd",
        &[("--report", "o.json")],
    ),
];

/// `writer` run on `input` with its outputs in `dir`, each named by `name`.
fn writes(writer: Writer, input: &Path, dir: &Path, name: impl Fn(&str) -> String) -> Command {
    let (command, options, _, outputs) = writer;
    let mut run = Command::new(env!("CARGO_BIN_EXE_oadec"));
    run.arg(command).arg(input).args(options);
    for (option, output) in outputs {
        run.arg(option).arg(dir.join(name(output)));
    }
    run
}

/// Of the other writers too, a write that fails leaves the old files and
/// nothing beside them.
#[test]
fn r19_p1_a_writer_whose_write_fails_leaves_the_old_files() {
    for writer in WRITERS {
        let dir = temp(&format!("writer-fails-{}", writer.0));
        let named = |n: &str| n.replacen('o', "o.fails-to-write", 1);
        for (_, old) in writer.3 {
            std::fs::write(dir.join(named(old)), OLD).unwrap();
        }
        let before = files(&dir);
        let o = writes(writer, &fixture(writer.2), &dir, named)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{}: {said}", writer.0);
        assert!(files(&dir) == before, "{}: {said}", writer.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Of the other writers too, a file held open by another program keeps its
/// bytes, and what was to replace it is whole beside it.
#[cfg(windows)]
#[test]
fn r19_p1_a_writer_whose_name_is_held_writes_beside_it() {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::thread::scope(|scope| {
        for writer in WRITERS {
            scope.spawn(move || {
                let dir = temp(&format!("writer-held-{}", writer.0));
                let name = writer.3[0].1;
                let run = || {
                    writes(writer, &fixture(writer.2), &dir, str::to_string)
                        .output()
                        .unwrap()
                };
                assert_eq!(run().status.code(), Some(0), "{}", writer.0);
                let whole = std::fs::read(dir.join(name)).unwrap();
                std::fs::write(dir.join(name), OLD).unwrap();
                let hold = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0x1 | 0x2)
                    .open(dir.join(name))
                    .unwrap();
                let o = run();
                drop(hold);
                let said = String::from_utf8_lossy(&o.stderr);
                assert_eq!(o.status.code(), Some(2), "{}: {said}", writer.0);
                let there = files(&dir);
                assert_eq!(there[name], OLD, "{}: {said}", writer.0);
                let kept = &there[&partial(name, name)];
                // a report holds the exit code and the time of its run
                assert!(
                    *kept == whole || name == "o.json" && kept.ends_with(b"}\n"),
                    "{}",
                    writer.0
                );
                assert!(there.keys().all(|n| !n.starts_with('.')), "{}", writer.0);
                std::fs::remove_dir_all(&dir).unwrap();
            });
        }
    });
}

/// Of the other writers too, a run killed at any moment leaves the old file
/// or the whole new one under the name, and beside it only files it was
/// writing.
#[test]
fn r19_p1_a_writer_that_is_killed_leaves_the_old_files() {
    std::thread::scope(|scope| {
        for writer in WRITERS {
            scope.spawn(move || {
                let dir = temp(&format!("writer-killed-{}", writer.0));
                let from = temp(&format!("writer-killed-{}-in", writer.0));
                let input = from.join("in.bin");
                let bytes = std::fs::read(fixture(writer.2)).unwrap();
                std::fs::write(&input, bytes.repeat((4 << 20) / bytes.len() + 1)).unwrap();
                let run = || writes(writer, &input, &dir, str::to_string);
                assert_ne!(
                    run().output().unwrap().status.code(),
                    Some(2),
                    "{}",
                    writer.0
                );
                let whole = files(&dir);
                let mut stopped = 0;
                for wait in [0, 3, 10, 30, 100] {
                    for old in whole.keys() {
                        std::fs::write(dir.join(old), OLD).unwrap();
                    }
                    let mut child = run()
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    // from the moment it has its file open, which a report
                    // has only at the end
                    while names(&dir).len() == whole.len() && child.try_wait().unwrap().is_none() {
                        std::thread::yield_now();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(wait));
                    child.kill().unwrap();
                    child.wait().unwrap();
                    for (name, bytes) in files(&dir) {
                        if name.starts_with(".oadec-") {
                            stopped += 1;
                            std::fs::remove_file(dir.join(name)).unwrap();
                        } else if bytes != OLD {
                            assert!(
                                bytes == whole[&name]
                                    || name == "o.json" && bytes.ends_with(b"}\n"),
                                "{} after {wait} ms: {name}",
                                writer.0
                            );
                        }
                    }
                }
                assert!(
                    stopped > 0 || writer.0 == "decode",
                    "{}: never stopped as it wrote",
                    writer.0
                );
                std::fs::remove_dir_all(&dir).unwrap();
                std::fs::remove_dir_all(&from).unwrap();
            });
        }
    });
}
