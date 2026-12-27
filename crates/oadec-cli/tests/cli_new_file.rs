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

/// The file of a route: a fixture, or several of them end to end, which are
/// named with `+` between them.
fn stream_file(names: &str) -> PathBuf {
    if !names.contains('+') {
        return fixture(names);
    }
    static MADE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("new-file-{names}"));
    let mut made = MADE.lock().unwrap();
    if !made.contains(&path) {
        let parts: Vec<Vec<u8>> = names
            .split('+')
            .map(|name| std::fs::read(fixture(name)).unwrap())
            .collect();
        std::fs::write(&path, parts.concat()).unwrap();
        made.push(path.clone());
    }
    path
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

/// Gives every file of `dir` a time at which it was made, `apart` seconds from
/// the one before: the files a run makes can have one time, and none may be
/// taken for another that a program holds; but one of the time of the input
/// can be taken for it (docs/output.md).
#[cfg(windows)]
fn made_at(dir: &Path, apart: u64) {
    use std::os::windows::fs::FileTimesExt as _;
    for (k, name) in (0..).zip(names(dir)) {
        let made = std::time::UNIX_EPOCH + std::time::Duration::from_secs((1 << 30) + k * apart);
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(name))
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_created(made))
            .unwrap();
    }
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
            assert_eq!(o.status.code(), Some(2), "{command:?} {input:?}: {said}");
            assert!(std::fs::read(&out).unwrap() == OLD, "{command:?}: {said}");
            assert!(o.stdout.is_empty(), "{command:?}: a summary of nothing");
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
    // what is no unit behind the last one: padding and tags
    let mut tag = b"TAG".to_vec();
    tag.resize(128, b' ');
    let mut ape = b"APETAGEX".to_vec();
    ape.resize(32, 0);
    let followed =
        [&[0; 1][..], &[0; 3], &[0; 64], &tag, &ape, &[1; 64]].map(|tail| [&stream, tail].concat());
    // the third unit from the end says it is longer than all that is left
    let mut at = 0;
    let mut starts = Vec::new();
    while at < stream.len() {
        starts.push(at);
        at += usize::from(u16::from_be_bytes([stream[at], stream[at + 1]]) & 0xFFF) * 2;
    }
    let mut damaged = stream.clone();
    let third = starts[starts.len() - 3];
    damaged[third..third + 4].copy_from_slice(&[0x3F, 0xFF, 0x11, 0x22]);
    let mut cases = vec![
        (&[1, 2, 3][..], 2, false, false),
        (&stream, 0, true, false),
        (&stream[..stream.len() - 5], 0, false, true),
        (&stream[..stream.len() - 40], 0, false, true),
        (&damaged, 0, true, false),
    ];
    cases.extend(followed.iter().map(|bytes| (&bytes[..], 0, true, false)));
    for (bytes, code, whole, partial) in cases {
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

/// Objects, a stereo stream without them, and objects again.
const GAP: &str = "authored-scene.mlp+truehd-20-44k.thd+authored-scene.mlp";

/// The ways a decode writes: the stream, the output's name and the options.
/// Between them they go through every writer of samples and of objects.
const ROUTES: [(&str, &str, &[&str]); 28] = [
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
    ("authored-scene.ec3", "o.wav", &["--render", "2.0"]),
    (
        "authored-scene.ec3",
        "o",
        &["--render", "2.0", "--split-mono"],
    ),
    ("truehd-51-88k.thd", "o", &["-p", "all"]),
    ("authored-scene.ec3", "o", &["--programme", "all", "--json"]),
    ("authored-scene.mlp", "o", &["--format", "damf"]),
    (
        "authored-scene.mlp",
        "o",
        &["--format", "damf", "--no-bed-conform", "--json"],
    ),
    (
        "authored-scene.mlp",
        "o",
        &["--format", "damf", "--metadata-only"],
    ),
    ("authored-scene.mlp", "o", &["--format", "adm"]),
    (
        GAP,
        "o",
        &["--format", "damf", "--on-layout-change", "split"],
    ),
    (
        GAP,
        "o",
        &["--format", "adm", "--on-layout-change", "split"],
    ),
    ("authored-scene.ec3", "o", &["--format", "damf"]),
    (
        "authored-scene.ec3",
        "o",
        &["--format", "damf", "--no-bed-conform"],
    ),
    ("authored-scene.ec3", "o", &["--format", "adm", "--json"]),
];
/// The routes that read a pipe to its end before they open an output.
const READS_FIRST: [usize; 2] = [8, 17];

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
/// An object output has its extensions whatever the name asked for is.
fn partial(asked: &str, name: &str) -> String {
    if let Some((stem, end)) = name.split_once(".atmos") {
        return format!("{stem}.partial.atmos{end}");
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if asked.contains('.') || ext == "wav" => {
            format!("{stem}.partial.{ext}")
        }
        _ => format!("{name}.partial"),
    }
}

/// What the partial file of `name` holds where the output is whole: the bytes
/// it has under its name, but for the header of a DAMF set, which names its
/// own files.
#[cfg(windows)]
fn as_partial(name: &str, bytes: &[u8]) -> Vec<u8> {
    let Some(stem) = name.strip_suffix(".atmos") else {
        return bytes.to_vec();
    };
    let header = std::str::from_utf8(bytes).unwrap();
    let [whole, partial] = [name.to_string(), format!("{stem}.partial.atmos")]
        .map(|root| format!("    metadata: {root}.metadata\n    audio: {root}.audio\n"));
    assert_eq!(header.matches(&whole).count(), 1, "{header}");
    header.replace(&whole, &partial).into_bytes()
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
    let o = decode(&stream_file(stream), false, &dir.join(name), options);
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
        let bytes = std::fs::read(stream_file(stream)).unwrap();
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
                        assert!(there[&partial].len() > 500, "{at}: {partial}");
                        assert!(said.contains(&partial), "{at}: {said}");
                        let warned = |l: &&str| l.contains(&partial) && l.contains("warning: ");
                        assert_eq!(said.lines().filter(warned).count(), 1, "{at}: {said}");
                    }
                    // and the summary gives no name that is not there
                    let out = String::from_utf8_lossy(&o.stdout);
                    assert!(!said.contains("o.partial.*") || name != "o", "{at}: {said}");
                    assert!(!out.contains("o.partial.*") || name != "o", "{at}: {out}");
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
        if READS_FIRST.contains(&k) {
            // killed as it writes in `r19_p1_a_writer_that_is_killed…`
            return;
        }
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
        let bytes = std::fs::read(stream_file(stream)).unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // more than is held of the head of a stream, and then nothing: the
        // run waits for the rest with its files open.
        for _ in 0..(3 << 20) / bytes.len() + 1 {
            stdin.write_all(&bytes).unwrap();
        }
        let began = std::time::Instant::now();
        while names(&dir).len() == made.len() {
            assert!(began.elapsed().as_secs() < 100, "{route:?}: opens no file");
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

/// A run killed between the moves of a DAMF set, which a file held open makes
/// long, leaves no `.atmos` file beside files of another set, and every byte
/// of the old set.
#[cfg(windows)]
#[test]
fn r19_p2_a_run_killed_between_the_moves_leaves_no_mixed_set() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let ends = ["", ".metadata", ".audio"];
    std::thread::scope(|scope| {
        for (k, held) in ["o.atmos.metadata", "o.atmos.audio"]
            .into_iter()
            .enumerate()
        {
            for (j, input) in ["authored-scene.mlp", "authored-scene.ec3"]
                .into_iter()
                .enumerate()
            {
                scope.spawn(move || {
                    let dir = temp(&format!("between{k}{j}"));
                    for end in ends {
                        let old = format!("old{end}");
                        std::fs::write(dir.join(format!("o.atmos{end}")), old).unwrap();
                    }
                    made_at(&dir, 0);
                    let hold = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0x1)
                        .open(dir.join(held))
                        .unwrap();
                    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
                        .args(["decode", s(&fixture(input)), "--format", "damf", "-o"])
                        .arg(dir.join("o"))
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    while dir.join("o.atmos").exists() {
                        assert!(
                            child.try_wait().unwrap().is_none(),
                            "{held}: no old root goes"
                        );
                        std::thread::yield_now();
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                    drop(hold);
                    let there = files(&dir);
                    assert!(!there.contains_key("o.atmos"), "{held}: {:?}", there.keys());
                    for end in ends {
                        let old = format!("old{end}").into_bytes();
                        let name = there.iter().find(|(_, bytes)| **bytes == old);
                        let (name, _) = name.unwrap_or_else(|| panic!("{held}: no {end}"));
                        let whole = format!("o.atmos{end}");
                        let kept = name.starts_with(&format!("{whole}.oadec-old-"));
                        assert!(*name == whole || kept, "{held}: {name}");
                    }
                    std::fs::remove_dir_all(&dir).unwrap();
                });
            }
        }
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
        let o = decode(&stream_file(stream), false, &dir.join(&name), options);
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
    // for reading alone, as players and scanners hold a file, for writing
    // too, and for nothing else at all
    for share in [0x1, 0x3, 0x0] {
        held_name(share, 0);
    }
    // each file of a set is one the others wait for
    held_name(0x1, 1);
    held_name(0x1, 2);
    held_name(0x0, 1);
    held_name(0x0, 2);
}

#[cfg(windows)]
fn held_name(share: u32, from_last: usize) {
    use std::os::windows::fs::OpenOptionsExt as _;
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("held{k}"), route);
        let dir = temp(&format!("held{k}"));
        for old in made.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        made_at(&dir, 0);
        let Some(held) = made.keys().rev().nth(from_last) else {
            return;
        };
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(dir.join(held))
            .unwrap();
        let o = decode(&stream_file(stream), false, &dir.join(name), options);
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
                // its summary, or its report, is as of a run where all is well
                let told = |out: &[u8]| String::from_utf8_lossy(out).contains(old.as_str());
                assert!(told(&o.stderr) || told(&o.stdout), "{route:?}: {said}");
            } else {
                assert_eq!(there[old], OLD, "{route:?}: {old}");
                let bytes = as_partial(old, bytes);
                assert!(there[&partial] == bytes, "{route:?}: {partial}");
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
    // objects and their core, at another rate from the middle on
    let rates = dir.join("rates.ec3");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let size = oadec_eac3::FrameHeader::parse(&bytes).unwrap().frame_bytes;
    let half = bytes.len() / size / 2 * size;
    for frame in bytes[half..].chunks_mut(size) {
        assert_eq!(frame[4] >> 6, 0, "48 kHz");
        frame[4] |= 0x40;
        oadec_eac3::repair::fix_crcs(frame).unwrap();
    }
    std::fs::write(&rates, &bytes).unwrap();
    let gap = stream_file(GAP);
    let gone = "the channels or the sampling frequency";
    let to = dir.join("to");
    for (input, options, code, kept, why) in [
        (&both, &[][..], 7, "o.partial.wav", "sampling frequency"),
        (&both, &["--json"], 7, "o.partial.wav", "sampling frequency"),
        (
            &both,
            &["-p", "all"],
            7,
            "o.p0.partial.wav",
            "sampling frequency",
        ),
        (
            &both,
            &["-p", "all", "--json"],
            7,
            "o.p0.partial.wav",
            "sampling frequency",
        ),
        (&both, &["--on-layout-change", "split"], 0, "", ""),
        (&rates, &[], 7, "o.partial.wav", "sampling frequency"),
        (
            &rates,
            &["--on-layout-change", "fixed", "--json"],
            7,
            "o.partial.wav",
            "sampling frequency",
        ),
        (
            &rates,
            &["--programme", "all"],
            7,
            "o.g0.partial.wav",
            "sampling frequency",
        ),
        (
            &rates,
            &["--render", "2.0"],
            7,
            "o.partial.wav",
            "sampling frequency",
        ),
        (
            &rates,
            &["--render", "2.0", "--split-mono"],
            7,
            "o.L.partial.wav",
            "sampling frequency",
        ),
        // frames of the one rate that say the other do not all decode
        (&rates, &["--on-layout-change", "split"], 7, "", ""),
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
        (&gap, &["--format", "damf"], 7, "o.wav.partial.atmos", gone),
        (
            &gap,
            &["--format", "damf", "--metadata-only"],
            7,
            "o.wav.partial.atmos.metadata",
            gone,
        ),
        (
            &gap,
            &["--format", "adm", "--json"],
            7,
            "o.wav.partial.wav",
            gone,
        ),
        (
            &rates,
            &["--format", "damf", "--json"],
            7,
            "o.wav.partial.atmos.audio",
            gone,
        ),
        (&rates, &["--format", "adm"], 7, "o.wav.partial.wav", gone),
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
            let found: Vec<_> = there.keys().collect();
            assert!(
                there.get(kept).is_some_and(|b| b.len() > 500),
                "{found:?} {at}"
            );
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
        let mut bytes = std::fs::read(stream_file(stream)).unwrap();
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
            // the events of a frame that is lost are not in the metadata
            let events = options.contains(&"--format")
                && (name.ends_with(".wav") || name.ends_with(".metadata"));
            let lost = made[name].len() - bytes.len();
            assert!(lost <= if events { 500 } else { 0 }, "{route:?}: {name}");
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

/// The route of a decode that reads a pipe whole first, from a file.
const PRESENTATIONS: Writer = (
    "decode",
    &["-p", "all"],
    "truehd-51-88k.thd",
    &[("-o", "o.wav")],
);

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
        for (writer, share) in WRITERS
            .into_iter()
            .flat_map(|w| [(w, 0x1), (w, 0x3), (w, 0x0)])
        {
            scope.spawn(move || {
                let dir = temp(&format!("writer-held-{share}-{}", writer.0));
                let name = writer.3[0].1;
                let run = || {
                    writes(writer, &fixture(writer.2), &dir, str::to_string)
                        .output()
                        .unwrap()
                };
                assert_eq!(run().status.code(), Some(0), "{}", writer.0);
                let whole = std::fs::read(dir.join(name)).unwrap();
                std::fs::write(dir.join(name), OLD).unwrap();
                made_at(&dir, 1);
                let hold = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(share)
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
        for writer in WRITERS.into_iter().chain([PRESENTATIONS]) {
            // how long a run writes depends on the machine: the input grows
            // until one is killed as it writes, but for the report, which is
            // written in one piece
            scope.spawn(move || {
                let stopped = [4, 16, 64, 256]
                    .into_iter()
                    .any(|mib| killed_as_it_wrote(writer, mib) || writer.3[0].0 == "--report");
                assert!(stopped, "{}: never stopped as it wrote", writer.0);
            });
        }
    });
}

/// Kills runs of `writer` on `mib` MiB, a while after each has its file open,
/// and holds what they leave to the rule. Whether one had not ended yet.
fn killed_as_it_wrote(writer: Writer, mib: usize) -> bool {
    let tag = format!("writer-killed-{}{}", writer.0, writer.3[0].0);
    let dir = temp(&tag);
    let from = temp(&format!("{tag}-in"));
    let input = from.join("in.bin");
    let bytes = std::fs::read(fixture(writer.2)).unwrap();
    std::fs::write(&input, bytes.repeat((mib << 20) / bytes.len() + 1)).unwrap();
    let run = || writes(writer, &input, &dir, str::to_string);
    let code = run().output().unwrap().status.code();
    assert_ne!(code, Some(2), "{}", writer.0);
    let whole = files(&dir);
    let mut stopped = false;
    for wait in [0, 3, 10, 30, 100] {
        for old in whole.keys() {
            std::fs::write(dir.join(old), OLD).unwrap();
        }
        let mut child = run()
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while names(&dir).len() == whole.len() && child.try_wait().unwrap().is_none() {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(wait));
        child.kill().unwrap();
        child.wait().unwrap();
        for (name, bytes) in files(&dir) {
            if name.starts_with(".oadec-") {
                stopped = true;
                std::fs::remove_file(dir.join(name)).unwrap();
            } else if bytes != OLD {
                // a report holds the time of its run
                assert!(
                    bytes == whole[&name] || name == "o.json" && bytes.ends_with(b"}\n"),
                    "{} after {wait} ms: {name}",
                    writer.0
                );
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&from).unwrap();
    stopped
}

/// The input of a decode is not what its partial output takes the name of,
/// for every route: a cut stream named as the partial file of the output, and
/// on Windows one that is whole with the name of the output held.
#[test]
fn r19_p1_an_input_named_as_partial_output_keeps_its_bytes() {
    every_route(|k, route| {
        let (stream, name, options) = route;
        let made = whole(&format!("partial-in{k}"), route);
        let first = made.keys().next().unwrap();
        let bytes = std::fs::read(stream_file(stream)).unwrap();
        for cut in [7, 0] {
            if cut == 0 && !cfg!(windows) {
                continue;
            }
            let dir = temp(&format!("partial-in{k}"));
            let input = dir.join(partial(name, first));
            std::fs::write(&input, &bytes[..bytes.len() - cut]).unwrap();
            std::fs::write(dir.join(first), OLD).unwrap();
            #[cfg(windows)]
            let hold = (cut == 0).then(|| {
                use std::os::windows::fs::OpenOptionsExt as _;
                made_at(&dir, 1);
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0x1 | 0x2)
                    .open(dir.join(first))
                    .unwrap()
            });
            let o = decode(&input, false, &dir.join(name), options);
            #[cfg(windows)]
            drop(hold);
            let said = String::from_utf8_lossy(&o.stderr);
            let at = format!("{route:?} cut by {cut}: {said}");
            assert!(
                std::fs::read(&input).unwrap() == bytes[..bytes.len() - cut],
                "{at}"
            );
            assert_eq!(std::fs::read(dir.join(first)).unwrap(), OLD, "{at}");
            let second = partial(name, first).replace(".partial", ".partial-2");
            assert!(dir.join(second).exists(), "{at}: {:?}", names(&dir));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    });
}

/// No file of a command is named as partial output of another can be: that is
/// refused before anything is opened, and every file stays.
#[test]
fn r19_p1_a_target_named_as_partial_output_of_another_is_refused() {
    let dir = temp("clash");
    let thd = fixture("truehd-51-88k.thd");
    let ec3 = fixture("authored-scene.ec3");
    let mlp = fixture("authored-scene.mlp");
    let coupled = fixture("../../../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3");
    let scene: &[&str] = &["--render", "2.0"];
    for (command, input, options, out, option, other) in [
        (
            "decode",
            &thd,
            &[][..],
            "o.wav",
            "--report",
            "o.partial.wav",
        ),
        ("decode", &thd, &[], "o.wav", "--report", "o.partial-2.wav"),
        ("decode", &thd, &[], "o.wav", "--events", "o.partial.wav"),
        (
            "decode",
            &thd,
            &[],
            "o.wav",
            "--pipeline-stats",
            "o.partial.wav",
        ),
        (
            "decode",
            &thd,
            &["--format", "pcm"],
            "o",
            "--report",
            "o.partial",
        ),
        (
            "decode",
            &thd,
            &["--split-mono"],
            "o.wav",
            "--report",
            "o.L.partial.wav",
        ),
        (
            "decode",
            &thd,
            &["--split-mono"],
            "o",
            "--report",
            "o.L.partial",
        ),
        (
            "decode",
            &thd,
            &["--on-layout-change", "split"],
            "o.wav",
            "--report",
            "o.002.partial.wav",
        ),
        (
            "decode",
            &thd,
            &["-p", "all"],
            "o.wav",
            "--report",
            "o.p1.partial.wav",
        ),
        (
            "decode",
            &ec3,
            &["--programme", "all"],
            "o",
            "--report",
            "o.g0.partial",
        ),
        ("decode", &ec3, scene, "o.wav", "--report", "o.partial.wav"),
        (
            "decode",
            &ec3,
            &["--format", "damf"],
            "o",
            "--loss-report",
            "o.partial.atmos",
        ),
        (
            "decode",
            &mlp,
            &["--format", "damf"],
            "o",
            "--loss-report",
            "o.partial.atmos",
        ),
        (
            "decode",
            &mlp,
            &["--format", "damf", "--metadata-only"],
            "o",
            "--report",
            "o.partial.atmos",
        ),
        (
            "decode",
            &mlp,
            &["--format", "damf", "--metadata-only"],
            "o",
            "--events",
            "o.partial.atmos",
        ),
        (
            "decode",
            &mlp,
            &["--format", "damf", "--metadata-only"],
            "r.partial",
            "--report",
            "r.atmos",
        ),
        // the report has a partial name too
        ("decode", &thd, &[], "r.partial.json", "--report", "r.json"),
        ("thd-demux", &thd, &[], "o.thd", "--core", "o.partial.thd"),
        ("thd-demux", &thd, &[], "o.partial.ac3", "--core", "o.ac3"),
        // what is read beside the input is no less a file of the user
        (
            "eac3-ecpl-inject",
            &coupled,
            &[],
            "o.ec3",
            "--plan",
            "o.partial.ec3",
        ),
    ] {
        for (name, bytes) in [(out, OLD), (other, b"# the other\n")] {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let before = files(&dir);
        let mut args = vec![command, s(input)];
        args.extend(options);
        let (out, other) = (dir.join(out), dir.join(other));
        args.extend(["-o", s(&out), option, s(&other)]);
        let o = oadec(&args);
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {said}");
        assert!(said.contains("partial output of"), "{args:?}: {said}");
        assert!(files(&dir) == before, "{args:?}: {:?}", names(&dir));
        for name in before.keys() {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
    }
    // standard output, redirected to a partial name
    for (args, input) in [
        (&["decode", "--json"][..], &thd),
        (&["decode"], &thd),
        (&["decode"], &ec3),
        (&["thd-demux"], &thd),
        (&["repair"], &ec3),
        (&["eac3-joc-config", "--dmx-config", "3"], &ec3),
        (&["eac3-joc-offset", "--offset-ts-bits", "3"], &ec3),
        (&["eac3-ecpl-inject"], &coupled),
    ] {
        let clash = std::fs::File::create(dir.join("o.partial.wav")).unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(args)
            .args([s(input), "-o", s(&dir.join("o.wav"))])
            .stdout(clash)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {said}");
        assert!(said.contains("against standard output"), "{args:?}: {said}");
        assert_eq!(names(&dir), ["o.partial.wav"], "{args:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Each part of a decode that is partial has the mark where a user looks for
/// it: a number after a name without an extension is no extension.
#[test]
fn r19_p1_the_parts_of_a_name_without_an_extension_are_marked_at_the_end() {
    let dir = temp("parts");
    let mut bytes = std::fs::read(fixture("truehd-20-44k.thd")).unwrap();
    bytes.extend(std::fs::read(fixture("truehd-51-88k.thd")).unwrap());
    bytes.truncate(bytes.len() - 7);
    let input = dir.join("both.thd");
    std::fs::write(&input, &bytes).unwrap();
    for (name, options, want) in [
        (
            "o",
            &["--format", "pcm"][..],
            &["o.002.partial", "o.partial"][..],
        ),
        ("o.wav", &[], &["o.002.partial.wav", "o.partial.wav"]),
        (
            "o",
            &["--split-mono"],
            &["o.002.L.partial", "o.L.partial", "o.R.partial"],
        ),
    ] {
        let to = dir.join("to");
        std::fs::create_dir(&to).unwrap();
        let mut all = vec!["--on-layout-change", "split"];
        all.extend(options);
        let o = decode(&input, false, &to.join(name), &all);
        let said = String::from_utf8_lossy(&o.stderr);
        let there = names(&to);
        for want in want {
            assert!(there.iter().any(|n| n == want), "{there:?}: {said}");
        }
        assert!(
            there
                .iter()
                .all(|n| partial(name, &n.replace(".partial", "")) == *n)
        );
        std::fs::remove_dir_all(&to).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The name of a folder is no name for an output, and the file a user names
/// with its unnamed stream is that file.
#[test]
fn r19_p1_a_folder_makes_no_output_and_an_unnamed_stream_is_the_file() {
    let dir = temp("odd-names");
    let thd = fixture("truehd-51-88k.thd");
    let mut ends = vec!["gone/", "gone/."];
    if cfg!(windows) {
        ends.push("gone\\");
    }
    for end in ends {
        let out = format!("{}/{end}", dir.display());
        for args in [
            &["decode", s(&thd), "-o", &out][..],
            &["thd-demux", s(&thd), "-o", &out],
            &["decode", s(&thd), "-o", NOWHERE, "--report", &out],
        ] {
            let o = oadec(args);
            assert_eq!(o.status.code(), Some(2), "{args:?}");
            assert!(names(&dir).is_empty(), "{args:?}: {:?}", names(&dir));
        }
    }
    if cfg!(windows) {
        let bytes = std::fs::read(&thd).unwrap();
        let cut = dir.join("cut.thd");
        std::fs::write(&cut, &bytes[..bytes.len() - 7]).unwrap();
        std::fs::write(dir.join("o.wav"), OLD).unwrap();
        let o = decode(&cut, false, &dir.join("o.wav::$DATA"), &[]);
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(names(&dir), ["cut.thd", "o.partial.wav", "o.wav"], "{said}");
        assert_eq!(std::fs::read(dir.join("o.wav")).unwrap(), OLD);
        let o = decode(&thd, false, &dir.join("o.wav::$DATA"), &[]);
        assert_eq!(o.status.code(), Some(0));
        assert_ne!(std::fs::read(dir.join("o.wav")).unwrap(), OLD);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Of the presentations of a decode without a report, one that cannot be
/// written takes back the others; with one, each is a decode of its own.
#[test]
fn r19_p1_a_presentation_that_cannot_be_written_takes_back_the_others() {
    let thd = fixture("truehd-51-88k.thd");
    let member = |p: usize| format!("o.fails-to-write.p1-only.p{p}.wav");
    for (options, alone) in [
        (&["-p", "all"][..], false),
        (&["-p", "all", "--json"], true),
    ] {
        let dir = temp("one-fails");
        for p in 0..2 {
            std::fs::write(dir.join(member(p)), OLD).unwrap();
        }
        let out = dir.join("o.fails-to-write.p1-only.wav");
        let o = decode(&thd, false, &out, options);
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{options:?}: {said}");
        let there = files(&dir);
        assert_eq!(there.len(), 2, "{options:?}: {:?}", there.keys());
        assert_eq!(there[&member(0)] != OLD, alone, "{options:?}: {said}");
        assert_eq!(there[&member(1)], OLD, "{options:?}: {said}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Presentations whose names are taken are all on the disk before one of them
/// takes its name: where the second cannot get there, all the old files stay,
/// and nothing is said to be written. With a report each is a decode of its
/// own. One that is new, or that is partial, is not put on the disk.
#[test]
fn r19_p2_a_presentation_that_does_not_reach_the_disk_takes_back_the_others() {
    let whole = stream_file("truehd-51-88k.thd");
    let changes = stream_file("truehd-20-44k.thd+truehd-51-88k.thd");
    let short = temp("no-disk-in").join("short.thd");
    let bytes = std::fs::read(&whole).unwrap();
    std::fs::write(&short, &bytes[..bytes.len() - 5]).unwrap();
    let (second, every) = ("o.fails-to-sync.p1-only", "o.fails-to-sync");
    let all = &["-p", "all"][..];
    for (k, (input, stem, options, old, code)) in [
        (&whole, second, all, true, 2),
        (&whole, second, &["-p", "all", "--split-mono"], true, 2),
        (&whole, second, &["-p", "all", "--json"], true, 2),
        (&whole, every, all, false, 0),
        (&changes, every, all, true, 7),
        (&short, every, all, true, 7),
    ]
    .into_iter()
    .enumerate()
    {
        let case = format!("{stem} {options:?} {old} {code}");
        let dir = temp(&format!("no-disk{k}"));
        // the names of the run, from one that is not to fail
        let o = decode(input, false, &dir.join("o.wav"), options);
        assert_ne!(o.status.code(), Some(2), "{case}");
        let made: Vec<String> = names(&dir)
            .iter()
            .map(|n| n.replace(".partial", "").replacen('o', stem, 1))
            .collect();
        assert!(!made.is_empty() && (code != 2 || made.len() >= 2), "{case}");
        for name in names(&dir) {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        for name in made.iter().filter(|_| old) {
            std::fs::write(dir.join(name), OLD).unwrap();
        }
        let out = dir.join(format!("{stem}.wav"));
        let o = decode(input, false, &out, options);
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(code), "{case}: {said}");
        let mut there = files(&dir);
        if old && code != 2 {
            for name in &made {
                let kept = there.remove(&partial(&format!("{stem}.wav"), name));
                assert!(kept.is_some(), "{case}: {name}: {said}");
            }
        }
        assert!(there.keys().eq(&made), "{case}: {:?}", there.keys());
        let alone = options.contains(&"--json");
        for (name, bytes) in &there {
            let stays = old && (!alone || name.contains(".p1."));
            assert_eq!(bytes == OLD, stays, "{case}: {name}: {said}");
        }
        if code == 2 && !alone {
            assert!(said.contains("writing "), "{case}: {said}");
            assert!(!said.contains("presentation 0: "), "{case}: {said}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::remove_dir_all(short.parent().unwrap()).unwrap();
}

/// Of the two streams of a dump, one that does not get to the disk leaves
/// both old files, as one that cannot be written does.
#[test]
fn r19_p2_a_core_that_does_not_reach_the_disk_leaves_both_old_files() {
    let dir = temp("no-disk-core");
    let (thd, core) = (dir.join("o.thd"), dir.join("o.fails-to-sync.ac3"));
    let input = temp("no-disk-core-in").join("in.thd");
    let bytes = std::fs::read(fixture("truehd-51-88k.thd")).unwrap();
    std::fs::write(&input, &bytes).unwrap();
    let run = || oadec(&["thd-demux", s(&input), "-o", s(&thd), "--core", s(&core)]);
    assert_eq!(run().status.code(), Some(0), "new names are not forced");
    for old in [&thd, &core] {
        std::fs::write(old, OLD).unwrap();
    }
    // partial files take the place of none
    std::fs::write(&input, &bytes[..bytes.len() - 5]).unwrap();
    assert_eq!(run().status.code(), Some(0), "partial files are not forced");
    for name in ["o.partial.thd", "o.fails-to-sync.partial.ac3"] {
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    std::fs::write(&input, &bytes).unwrap();
    let o = run();
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{said}");
    let there = files(&dir);
    assert_eq!(there.len(), 2, "{:?}", there.keys());
    assert!(there.values().all(|b| b == OLD), "{said}");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(input.parent().unwrap()).unwrap();
}

/// A report that is a second name of a file of the output is refused where
/// another program keeps the file to itself too, before anything is written.
#[cfg(windows)]
#[test]
fn r19_p2_a_second_name_of_a_held_file_is_refused() {
    use std::os::windows::fs::OpenOptionsExt as _;
    for (k, (name, file, options)) in [
        ("o", "o.atmos", &["--format", "damf"][..]),
        ("o.wav", "o.wav", &[]),
    ]
    .into_iter()
    .enumerate()
    {
        for share in [0x0, 0x2 | 0x4] {
            let dir = temp(&format!("held-second{k}-{share}"));
            let report = dir.join("r.json");
            std::fs::write(dir.join(file), OLD).unwrap();
            std::fs::hard_link(dir.join(file), &report).unwrap();
            let hold = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(share)
                .open(&report)
                .unwrap();
            let options = [options, &["--report", s(&report)]].concat();
            let input = fixture("authored-scene.mlp");
            let o = decode(&input, false, &dir.join(name), &options);
            drop(hold);
            let said = String::from_utf8_lossy(&o.stderr);
            assert_eq!(o.status.code(), Some(2), "{file} {share}: {said}");
            assert!(said.contains("r.json"), "{file} {share}: {said}");
            assert_eq!(names(&dir), [file, "r.json"], "{share}: {said}");
            assert!(files(&dir).values().all(|b| b == OLD), "{file} {share}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

/// The report of what an object output lost, whose name is held, is not kept
/// under the name of the input.
#[cfg(windows)]
#[test]
fn r19_p1_a_loss_report_is_not_written_over_the_input() {
    use std::os::windows::fs::OpenOptionsExt as _;
    for stream in ["authored-scene.ec3", "authored-scene.mlp"] {
        let dir = temp("loss-report");
        let bytes = std::fs::read(stream_file(stream)).unwrap();
        let input = dir.join("loss.partial.json");
        std::fs::write(&input, &bytes).unwrap();
        let loss = dir.join("loss.json");
        std::fs::write(&loss, OLD).unwrap();
        made_at(&dir, 1);
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&loss)
            .unwrap();
        let options = ["--format", "damf", "--loss-report", s(&loss)];
        let o = decode(&input, false, &dir.join("o"), &options);
        drop(hold);
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{stream}: {said}");
        assert!(std::fs::read(&input).unwrap() == bytes, "{stream}: {said}");
        assert_eq!(std::fs::read(&loss).unwrap(), OLD, "{stream}: {said}");
        assert!(said.contains("loss.partial-2.json"), "{stream}: {said}");
        assert!(dir.join("loss.partial-2.json").exists(), "{stream}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A target that leads to a partial name through a link is refused as well.
#[cfg(unix)]
#[test]
fn r19_p1_a_link_to_partial_output_of_another_is_refused() {
    let dir = temp("clash-link");
    let report = dir.join("report.json");
    std::fs::write(dir.join("o.partial.wav"), OLD).unwrap();
    std::os::unix::fs::symlink("o.partial.wav", &report).unwrap();
    let thd = fixture("truehd-51-88k.thd");
    let o = decode(&thd, false, &dir.join("o.wav"), &["--report", s(&report)]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(names(&dir), ["o.partial.wav", "report.json"]);
    assert_eq!(std::fs::read(dir.join("o.partial.wav")).unwrap(), OLD);
    std::fs::remove_dir_all(&dir).unwrap();
}
