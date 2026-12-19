//! `decode --aht-coupling-fill none|dolby`: the fill of a coupling channel
//! coded with the hybrid transform, from the command line.
//!
//! What the fill draws is held in the library
//! (`oadec-eac3/src/frame.rs`, `aht_coupling_zero_bins_follow_the_identified_fill`);
//! what is held here is the switch. Unasked, the decode is the one asked
//! `dolby`, and says nothing of it; asked `dolby`, it says so on one line of
//! the error stream; asked `none`, the fill is left out. A stream whose
//! coupling channel is not coded with the hybrid transform (every fixture
//! but one: AC-3, E-AC-3 5.1 and 7.1, JOC and TrueHD) decodes to the same
//! bytes whatever is asked, to PCM, to every programme and to objects. Where the fill has nothing to act on -- a TrueHD stream, a
//! decode without dither -- the line says so instead (decision D24 of
//! round 8, as `--joc-compat dolby` does where it has none); and a command
//! line that is refused, or a stream that cannot be opened, says nothing of
//! it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// What `dolby` says where it acts: an AC-3 family decode with dither.
const DOLBY: &str = "aht coupling fill: dolby, the default: the coefficients without bits of \
                     an E-AC-3 coupling channel coded with the hybrid transform take the dither \
                     Dolby's decoder was measured to draw; enhanced coupling takes none\n";

/// What `dolby` says where it has nothing to act on.
const NOTHING: &str = "aht coupling fill: dolby changes nothing here: it applies to an AC-3 or \
                       E-AC-3 decode with dither, where a coupling channel is coded with the \
                       hybrid transform\n";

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

/// What a run prints, without the time it took: the `speed:` line of a
/// TrueHD decode, the `Speed:` line of the report of an AC-3 family decode,
/// and the time after `decode errors` on the `core:` line of an object
/// decode of E-AC-3 differ from one run to the next.
fn steady(bytes: &[u8]) -> String {
    text(bytes)
        .lines()
        .filter(|l| !l.starts_with("speed: ") && !l.starts_with("Speed: "))
        .map(|l| match l.find("decode errors") {
            Some(at) if l.starts_with("core: ") => &l[..at],
            _ => l,
        })
        .fold(String::new(), |all, l| all + l + "\n")
}

/// A folder of its own for every test, which run side by side, and the same
/// one for the runs of one test: a run prints where it wrote.
fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oadec-aht-coupling-fill-{tag}-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fixture of either test folder, by name.
fn fixture(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cli = root.join("tests/fixtures").join(name);
    if cli.exists() {
        cli
    } else {
        root.join("../oadec-eac3/tests/fixtures").join(name)
    }
}

/// The three ways to ask: not at all, `none` and `dolby`.
const ASKED: [&[&str]; 3] = [
    &[],
    &["--aht-coupling-fill", "none"],
    &["--aht-coupling-fill", "dolby"],
];

/// What a run left: every file it wrote under its folder, by name, its
/// standard output and its error stream.
struct Run {
    files: Vec<(String, Vec<u8>)>,
    stdout: String,
    stderr: String,
}

/// `oadec decode <name> -o <dir>/out.pcm --format pcm` with `extra`; the run
/// must succeed and write something.
fn pcm(name: &str, extra: &[&str]) -> Run {
    let path = fixture(name);
    let dir = temp("pcm");
    let out = dir.join("out.pcm");
    let mut args = vec![
        "decode",
        path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--format",
        "pcm",
    ];
    args.extend_from_slice(extra);
    let run = oadec(&args);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{name} {extra:?}: {}",
        text(&run.stderr)
    );
    let files = written(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        files.iter().any(|(_, b)| !b.is_empty()),
        "{name} {extra:?}: nothing decoded"
    );
    Run {
        files,
        stdout: steady(&run.stdout),
        stderr: steady(&run.stderr),
    }
}

/// What `asked` says on a run of `name` with `scope`: nothing unasked or
/// asked `none`; with `dolby`, [`NOTHING`] for a TrueHD stream and a decode
/// without dither, [`DOLBY`] for any other.
fn said(name: &str, scope: &[&str], asked: &[&str]) -> Option<&'static str> {
    if !asked.contains(&"dolby") {
        None
    } else if name.ends_with(".thd") || name.ends_with(".mlp") || scope.contains(&"--no-dither") {
        Some(NOTHING)
    } else {
        Some(DOLBY)
    }
}

/// The error stream of a run that asked, against the run that did not: the
/// line `said` once, and the rest as it was.
fn holds(stderr: &str, plain: &str, said: Option<&str>, what: &str) {
    match said {
        None => assert_eq!(stderr, plain, "{what}"),
        Some(line) => {
            assert_eq!(stderr.matches(line).count(), 1, "{what}: {stderr}");
            assert_eq!(stderr.replacen(line, "", 1), plain, "{what}: the rest");
        }
    }
    assert!(
        said.is_some() || !stderr.contains("aht coupling fill"),
        "{what}: {stderr}"
    );
}

/// Every way a decode to samples is made: to a file (`decode::run`,
/// `eac3::decode`), read as it arrives with a report (`--json`, the stream
/// decode), every programme and every presentation (`every::decode`, and
/// `-p all` without a report, `decode::run_every`), and without dither.
#[test]
fn asked_or_not_a_stream_without_it_decodes_to_the_same_bytes() {
    for name in [
        "ac3-20-coupled.ac3",
        "eac3-20-coupled.ec3",
        "eac3-71-tones.ec3",
        "joc-512-tones.ec3",
        "authored-scene.ec3",
        "truehd-20-44k.thd",
    ] {
        // --no-dither is refused for a TrueHD stream, --programme all too
        let scopes: &[&[&str]] = if name.ends_with(".thd") {
            &[&[], &["--json"], &["-p", "all"], &["-p", "all", "--json"]]
        } else {
            &[
                &[],
                &["--json"],
                &["--programme", "all"],
                &["--no-dither"],
                &["--no-dither", "--json"],
                &["--no-dither", "--programme", "all"],
            ]
        };
        for &scope in scopes {
            let plain = pcm(name, scope);
            for asked in ASKED {
                let extra: Vec<&str> = scope.iter().chain(asked.iter()).copied().collect();
                let what = format!("{name} {extra:?}");
                let run = pcm(name, &extra);
                assert!(run.files == plain.files, "{what}: the decode changed");
                assert_eq!(run.stdout, plain.stdout, "{what}: stdout");
                holds(&run.stderr, &plain.stderr, said(name, scope, asked), &what);
            }
        }
    }
}

/// On a stream whose coupling channel is coded with the hybrid transform, in
/// every way a decode to samples is made: unasked, the decode is the one
/// asked `dolby`, without its line, and not the one asked `none`; without
/// dither the three are the same.
#[test]
fn unasked_a_stream_with_it_takes_dolbys_fill() {
    let name = "eac3-51-hybrid-coupled.ec3";
    for scope in [
        &[][..],
        &["--json"],
        &["--programme", "all"],
        &["--programme", "all", "--json"],
        &["--no-dither"],
        &["--no-dither", "--json"],
    ] {
        let [plain, none, dolby] = ASKED.map(|asked| {
            let extra: Vec<&str> = scope.iter().chain(asked.iter()).copied().collect();
            pcm(name, &extra)
        });
        assert!(plain.files == dolby.files, "{scope:?}: not dolby's");
        assert_eq!(
            plain.files != none.files,
            !scope.contains(&"--no-dither"),
            "{scope:?}: against none"
        );
        holds(
            &none.stderr,
            &plain.stderr,
            None,
            &format!("{scope:?} none"),
        );
        let line = said(name, scope, &["dolby"]);
        holds(
            &dolby.stderr,
            &plain.stderr,
            line,
            &format!("{scope:?} dolby"),
        );
    }
}

/// `compare` decodes as `decode` does when nothing is asked of it: the
/// decode of the same command line is its reference to the bit, and a decode
/// without the fill is not.
#[test]
fn compare_takes_the_fill_decode_takes() {
    let name = "eac3-51-hybrid-coupled.ec3";
    let dir = temp("compare");
    let reference = dir.join("ref.pcm");
    let equal_channels = [&[][..], &["--aht-coupling-fill", "none"]].map(|asked| {
        let run = pcm(name, asked);
        std::fs::write(&reference, &run.files[0].1).unwrap();
        let run = oadec(&[
            "compare",
            fixture(name).to_str().unwrap(),
            "--reference",
            reference.to_str().unwrap(),
        ]);
        let said = text(&run.stdout);
        assert_eq!(run.status.code(), Some(0), "{asked:?}: {said}");
        // the channels whose SNR against the reference is infinite
        said.lines()
            .filter(|l| l.split_whitespace().nth(3) == Some("inf"))
            .count()
    });
    let _ = std::fs::remove_dir_all(&dir);
    // without the fill, the LFE alone, which is never coupled
    assert_eq!(equal_channels, [6, 1]);
}

/// Every file a run wrote under `dir`, by name, with its bytes.
fn written(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

/// `oadec decode <file> -o <dir>/scene --format damf` with `extra`: the run.
fn objects(file: &Path, extra: &[&str]) -> Run {
    let dir = temp("objects");
    let base = dir.join("scene");
    let mut args = vec![
        "decode",
        file.to_str().unwrap(),
        "-o",
        base.to_str().unwrap(),
        "--format",
        "damf",
    ];
    args.extend_from_slice(extra);
    let run = oadec(&args);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{} {extra:?}: {}",
        file.display(),
        text(&run.stderr)
    );
    let files = written(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!files.is_empty(), "{extra:?}: nothing written");
    Run {
        files,
        stdout: steady(&run.stdout),
        stderr: steady(&run.stderr),
    }
}

/// The objects of an E-AC-3 JOC stream, and of a TrueHD stream, where the
/// fill has nothing to act on. No fixture has both JOC objects and a coupling
/// channel coded with the hybrid transform, so that the option reaches the
/// decode is held by what is said: the line is of the fill in the options the
/// decode is given, and a decode given none where `dolby` was asked says
/// nothing.
#[test]
fn asked_or_not_the_objects_of_a_stream_are_the_same() {
    for name in ["authored-scene.ec3", "authored-scene.mlp"] {
        let file = fixture(name);
        let plain = objects(&file, &[]);
        for asked in ASKED {
            let what = format!("{name} {asked:?}");
            let run = objects(&file, asked);
            assert!(run.files == plain.files, "{what}: the objects changed");
            assert_eq!(run.stdout, plain.stdout, "{what}: stdout");
            let fill = said(name, &[], asked);
            holds(&run.stderr, &plain.stderr, fill, &what);
            if let Some(line) = fill {
                assert!(run.stderr.starts_with(line), "{what}: {}", run.stderr);
            }
        }
    }
}

/// A render of the objects says the fill where it is given, as a decode to
/// objects does, and says nothing of the default. The line is of the fill in
/// the options the decode is given, as there, which holds that it gets there.
#[test]
fn a_render_says_the_fill_only_where_it_is_given() {
    for name in ["authored-scene.ec3", "authored-scene.mlp"] {
        let render = ["--render", "5.1"];
        let plain = pcm(name, &render);
        for asked in ASKED {
            let what = format!("{name} {asked:?}");
            let run = pcm(name, &[&render[..], asked].concat());
            assert!(run.files == plain.files, "{what}: the render changed");
            holds(&run.stderr, &plain.stderr, said(name, &[], asked), &what);
        }
    }
}

/// Finding B1 of the round 8 review: what `--aht-coupling-fill dolby` says
/// is said only once every refusal of the command line has passed and the
/// stream is open, so that a run that is refused says nothing of a fill it
/// never drew. A stream that is not there; an object option, a frame rate,
/// `--decorrelate` with objects, every programme to standard output and an
/// option of an AC-3 family decode given to a TrueHD stream, each refused
/// before the stream is read; a start given to a decode of an E-AC-3 stream
/// as it arrives, and every programme of a TrueHD stream, each refused once
/// the stream has told what it is: each ends on its error alone.
#[test]
fn dolby_says_nothing_before_a_refusal() {
    let dir = temp("refused");
    let out = dir.join("out.pcm");
    let out = out.to_str().unwrap();
    let missing = dir.join("missing.ec3");
    let eac3 = fixture("eac3-20-coupled.ec3");
    let thd = fixture("truehd-20-44k.thd");
    let (missing, eac3, thd) = (
        missing.to_str().unwrap(),
        eac3.to_str().unwrap(),
        thd.to_str().unwrap(),
    );
    for (args, error) in [
        (vec![missing, "-o", out, "--format", "pcm"], "missing.ec3"),
        (
            vec![missing, "-o", out, "--format", "pcm", "--json"],
            "missing.ec3",
        ),
        (
            vec![eac3, "-o", out, "--format", "pcm", "--fps", "24"],
            "--fps",
        ),
        (
            vec![eac3, "-o", out, "--format", "pcm", "--all-events"],
            "--format damf or adm",
        ),
        (
            vec![eac3, "-o", out, "--format", "damf", "--decorrelate"],
            "--decorrelate",
        ),
        (
            vec![eac3, "-o", out, "--format", "damf"],
            "the first frame carries no JOC payload",
        ),
        (
            vec![eac3, "-o", out, "--format", "adm"],
            "the first frame carries no JOC payload",
        ),
        (
            vec![eac3, "-o", out, "--render", "5.1"],
            "the first frame carries no JOC payload",
        ),
        (
            vec![eac3, "-o", out, "--format", "damf", "--joc-lag", "0"],
            "the first frame carries no JOC payload",
        ),
        (
            vec![eac3, "-o", "-", "--format", "pcm", "--programme", "all"],
            "--programme all",
        ),
        (
            vec![thd, "-o", out, "--format", "pcm", "--no-dither"],
            "--no-dither",
        ),
        (
            vec![eac3, "-o", out, "--format", "pcm", "--json", "--start", "1"],
            "--start",
        ),
        (
            vec![thd, "-o", out, "--format", "pcm", "--programme", "all"],
            "--programme all",
        ),
    ] {
        let mut line = vec!["decode"];
        line.extend(args);
        let plain = oadec(&line);
        line.extend(["--aht-coupling-fill", "dolby"]);
        let run = oadec(&line);
        let err = text(&run.stderr);
        let what = format!("{line:?}");
        assert_eq!(run.status.code(), Some(2), "{what}: {err}");
        assert!(err.contains(error), "{what}: {err}");
        assert!(!err.contains("aht coupling fill"), "{what}: {err}");
        assert_eq!(err, text(&plain.stderr), "{what}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_fill_it_does_not_know_is_refused() {
    let path = fixture("eac3-20-coupled.ec3");
    let run = oadec(&[
        "decode",
        path.to_str().unwrap(),
        "-o",
        "-",
        "--format",
        "pcm",
        "--aht-coupling-fill",
        "spread",
    ]);
    assert_eq!(run.status.code(), Some(2));
    assert!(run.stdout.is_empty());
    assert!(
        text(&run.stderr).contains("--aht-coupling-fill"),
        "{}",
        text(&run.stderr)
    );
}
