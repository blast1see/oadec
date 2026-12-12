//! A stream on standard input is the stream in its file.
//!
//! Every command that reads a stream takes `-` for standard input. For every
//! fixture the reports, the exit codes and the deliveries of a stream piped
//! in are the ones of the file, but for the name: a report calls the stream
//! `<stdin>` where it would give the path.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const STDIN: &str = "<stdin>";

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run oadec")
}

/// Runs `oadec` with `bytes` on its standard input, through a pipe. The
/// bytes are written from a thread of their own: a pipe holds less than a
/// stream, and the command reads it while it is being written.
fn piped(args: &[&str], bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().expect("a pipe");
    let bytes = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        // a command that refuses its arguments ends without reading
        let _ = stdin.write_all(&bytes);
    });
    let out = child.wait_with_output().expect("waited");
    writer.join().expect("the writer ended");
    out
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-stdin-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every stream among the fixtures, by name.
fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("the fixtures")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("thd" | "mlp" | "ec3")
            )
        })
        .collect();
    found.sort();
    assert_eq!(found.len(), 10, "{found:?}");
    found
}

fn fixture(name: &str) -> PathBuf {
    fixtures()
        .into_iter()
        .find(|p| p.ends_with(name))
        .expect("the fixture")
}

/// A report without what the clock put in it, and with `name` where it
/// names its stream.
fn steady(value: &mut Value, path: &str, name: &str) {
    match value {
        Value::Object(map) => {
            map.remove("seconds");
            map.remove("realtime_factor");
            map.values_mut().for_each(|v| steady(v, path, name));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| steady(v, path, name)),
        Value::String(s) if s == path => *s = name.to_string(),
        _ => {}
    }
}

fn report(out: &Output, path: &str) -> Value {
    let mut value: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}{}", text(&out.stdout), text(&out.stderr)));
    steady(&mut value, path, STDIN);
    value
}

/// The lines a command printed, without the one that says how long it took
/// and with `<stdin>` where the path stood.
fn lines(bytes: &[u8], path: &str) -> Vec<String> {
    text(bytes)
        .lines()
        .filter(|line| !line.to_ascii_lowercase().starts_with("speed:"))
        .map(|line| line.replace(path, STDIN))
        .collect()
}

#[test]
fn a_report_of_a_stream_piped_in_is_the_report_of_its_file() {
    let mut named = 0;
    for path in fixtures() {
        let name = path.to_str().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        for command in [
            vec!["info", "--json"],
            vec!["verify", "--json"],
            vec!["verify", "--json", "--decode"],
            vec!["emdf", "--json"],
            vec!["oamd", "--json"],
        ] {
            let (mut of_file, mut of_pipe) = (command.clone(), command.clone());
            of_file.push(name);
            of_pipe.push("-");
            let (file, pipe) = (oadec(&of_file), piped(&of_pipe, &bytes));
            assert_eq!(pipe.status.code(), file.status.code(), "{command:?} {name}");
            assert_eq!(
                report(&pipe, name),
                report(&file, name),
                "{command:?} {name}"
            );
            assert_eq!(lines(&pipe.stderr, name), lines(&file.stderr, name));
            named += usize::from(text(&pipe.stdout).contains(STDIN));
        }
        for command in [
            vec!["info"],
            vec!["verify"],
            vec!["verify", "--decode"],
            vec!["emdf"],
            vec!["oamd"],
        ] {
            let (mut of_file, mut of_pipe) = (command.clone(), command.clone());
            of_file.push(name);
            of_pipe.push("-");
            let (file, pipe) = (oadec(&of_file), piped(&of_pipe, &bytes));
            assert_eq!(pipe.status.code(), file.status.code(), "{command:?} {name}");
            assert_eq!(
                lines(&pipe.stdout, name),
                lines(&file.stdout, name),
                "{command:?} {name}"
            );
            assert_eq!(lines(&pipe.stderr, name), lines(&file.stderr, name));
            assert!(!text(&pipe.stdout).contains(name), "{command:?} {name}");
        }
    }
    // the reports that name their stream called it by the name of the pipe
    assert!(named >= 20, "{named} reports named their stream");
}

#[test]
fn a_decode_of_a_stream_piped_in_writes_what_the_decode_of_its_file_writes() {
    let dir = temp("decode");
    let mut compared = 0;
    for path in fixtures() {
        let name = path.to_str().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let scene = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("authored-scene"));
        let mut formats = vec!["pcm", "wav"];
        if scene {
            formats.extend(["damf", "adm"]);
        }
        for format in formats {
            let (by_file, by_pipe) = (dir.join("file"), dir.join("pipe"));
            for d in [&by_file, &by_pipe] {
                let _ = std::fs::remove_dir_all(d);
                std::fs::create_dir_all(d).unwrap();
            }
            let target = |d: &Path| d.join("out").to_str().unwrap().to_string();
            let file = oadec(&["decode", name, "--format", format, "-o", &target(&by_file)]);
            let pipe = piped(
                &["decode", "-", "--format", format, "-o", &target(&by_pipe)],
                &bytes,
            );
            let at = format!("{format} of {name}");
            assert_eq!(pipe.status.code(), file.status.code(), "{at}");
            assert_eq!(file.status.code(), Some(0), "{at}: {}", text(&file.stderr));
            let mut written: Vec<String> = std::fs::read_dir(&by_file)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            written.sort();
            assert!(!written.is_empty(), "{at}");
            for file in written {
                let (a, b) = (by_file.join(&file), by_pipe.join(&file));
                assert!(
                    std::fs::read(&a).unwrap() == std::fs::read(&b).expect("the pipe wrote it too"),
                    "{at}: {file} differs"
                );
                compared += 1;
            }
        }
    }
    // two files for every fixture, and four more for each of the two scenes
    assert_eq!(compared, 10 * 2 + 2 * 4);
    std::fs::remove_dir_all(&dir).ok();
}

/// The two commands that look into a stream and the one that holds it
/// against a reference take a pipe as well.
#[test]
fn the_other_commands_that_read_a_stream_take_a_pipe() {
    let dir = temp("others");
    let path = fixture("truehd-51-88k.thd");
    let name = path.to_str().unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let file = oadec(&["au", "--index", "0", "--json", name]);
    let pipe = piped(&["au", "--index", "0", "--json", "-"], &bytes);
    assert_eq!(file.status.code(), Some(0), "{}", text(&file.stderr));
    assert_eq!(pipe.status.code(), Some(0), "{}", text(&pipe.stderr));
    assert_eq!(report(&pipe, name), report(&file, name));

    // the samples of the file are what a pipe of the same stream decodes to
    let reference = dir.join("reference.pcm");
    let reference_name = reference.to_str().unwrap();
    let decoded = oadec(&[
        "decode",
        name,
        "-p",
        "1",
        "--format",
        "pcm",
        "-o",
        reference_name,
    ]);
    assert_eq!(decoded.status.code(), Some(0), "{}", text(&decoded.stderr));
    let pipe = piped(
        &[
            "compare",
            "-",
            "-p",
            "1",
            "-r",
            reference_name,
            "--reference-format",
            "s24le",
        ],
        &bytes,
    );
    assert_eq!(
        pipe.status.code(),
        Some(0),
        "{}{}",
        text(&pipe.stdout),
        text(&pipe.stderr)
    );

    let ec3 = fixture("authored-scene.ec3");
    let ec3_name = ec3.to_str().unwrap();
    let file = oadec(&["eac3-blocks", ec3_name, "--frame", "0"]);
    let pipe = piped(
        &["eac3-blocks", "-", "--frame", "0"],
        &std::fs::read(&ec3).unwrap(),
    );
    assert_eq!(pipe.status.code(), file.status.code());
    assert_eq!(file.status.code(), Some(0), "{}", text(&file.stderr));
    assert_eq!(lines(&pipe.stdout, ec3_name), lines(&file.stdout, ec3_name));
    std::fs::remove_dir_all(&dir).ok();
}

/// A pipe that gives nothing, or bytes that are no stream, is told what a
/// file of them is told, by its own name: by a command that reads it as it
/// arrives, and by one that takes it into memory whole (`compare`).
#[test]
fn a_pipe_that_holds_no_stream_is_refused_by_name() {
    let dir = temp("refused");
    let out = dir.join("out.pcm");
    let out_name = out.to_str().unwrap();
    let reference = dir.join("reference.pcm");
    std::fs::write(&reference, [0u8; 4096]).unwrap();
    let reference_name = reference.to_str().unwrap();
    for bytes in [Vec::new(), vec![0x5Au8; 4096]] {
        for command in [
            vec!["info", "-"],
            vec!["verify", "-"],
            vec!["emdf", "-"],
            vec!["oamd", "-"],
            vec!["decode", "-", "-o", out_name],
            vec!["compare", "-", "-r", reference_name],
        ] {
            let refused = piped(&command, &bytes);
            assert_eq!(refused.status.code(), Some(2), "{command:?}");
            assert_eq!(
                text(&refused.stderr).trim_end(),
                "error: no TrueHD access unit or E-AC-3 syncframe found in <stdin>",
                "{command:?}"
            );
            assert!(refused.stdout.is_empty(), "{command:?}");
        }
    }
    assert!(!out.exists(), "a refused decode left a file");
    std::fs::remove_dir_all(&dir).ok();
}

/// An empty pipe to a render or an object output, which read their stream
/// once as it arrives, is told that it holds no access unit (exit 2), as
/// v0.13.0 told a render that read the pipe whole, and not that the stream
/// was read already: a stream that ends within the head that tells the
/// codecs apart has nothing past it.
#[test]
fn r11_p9_an_empty_pipe_to_a_render_holds_no_access_unit() {
    let dir = temp("empty-once");
    for (case, extra) in [
        ("render", &["--render", "5.1"][..]),
        ("damf", &["--format", "damf"][..]),
        ("adm", &["--format", "adm"][..]),
    ] {
        let out = dir.join(case);
        let args = [&["decode", "-", "-o", out.to_str().unwrap()][..], extra].concat();
        let o = piped(&args, &[]);
        let said = text(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{case}: {said}");
        assert!(said.contains("no access units found"), "{case}: {said}");
        assert!(!said.contains("already was"), "{case}: {said}");
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "a file was left"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A stream longer than a pipe holds, and longer than one piece of what is
/// read: the stream of a fixture several hundred times over is as many
/// times the access units.
#[test]
fn a_long_stream_comes_through_a_pipe_whole() {
    let path = fixture("truehd-20-44k.thd");
    let once = std::fs::read(&path).unwrap();
    let units = |out: &Output| -> u64 {
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", text(&out.stderr)));
        report["units"].as_u64().expect("a count")
    };
    let single = units(&oadec(&["verify", "--json", path.to_str().unwrap()]));
    // past 40 MiB: three pieces of sixteen
    let times = (40 << 20) / once.len() + 1;
    let long = once.repeat(times);
    let out = piped(&["verify", "--json", "-"], &long);
    assert_eq!(units(&out), single * times as u64);
}

/// Bytes a stream piped into a report command may make the process hold at
/// its most, whatever the length of the stream (round 5, gate 3).
const PEAK: u64 = 64 << 20;

/// The most memory process `pid` has held so far, as the system counts it:
/// the high-water mark of its resident set on Linux, its peak working set on
/// Windows. `None` where neither can be asked.
fn peak_bytes(pid: u32) -> Option<u64> {
    if cfg!(target_os = "linux") {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let kib = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
        let kib: u64 = kib.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kib << 10)
    } else if cfg!(windows) {
        let said = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("(Get-Process -Id {pid}).PeakWorkingSet64"),
            ])
            .output()
            .ok()?;
        text(&said.stdout).trim().parse().ok()
    } else {
        None
    }
}

/// Runs `oadec` with what `feed` writes on its standard input. Once `feed`
/// has written everything, and before the pipe is closed, the command has
/// read all but what the pipe holds and waits for the end: the most memory
/// it has held by then is asked for, and is what is handed back with what
/// the command printed.
fn piped_with_peak(args: &[&str], feed: impl FnOnce(&mut dyn Write)) -> (Output, Option<u64>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().expect("a pipe");
    feed(&mut stdin);
    let peak = peak_bytes(child.id());
    drop(stdin);
    (child.wait_with_output().expect("waited"), peak)
}

/// What each report command is run as over a long stream, and the exit
/// codes it may end with: a stream that is a fixture over and over is
/// judged, and may be judged unclean where one copy meets the next; `au`
/// walks to the end looking for a unit that is not there.
const LONG_RUNS: [(&[&str], &[i32]); 6] = [
    (&["info", "--json", "-"], &[0]),
    (&["verify", "--json", "-"], &[0, 7]),
    (&["verify", "--json", "--decode", "-"], &[0, 7]),
    (&["emdf", "--json", "-"], &[0, 7]),
    (&["oamd", "--json", "-"], &[0, 7]),
    (&["au", "--index", "4000000000", "-"], &[2]),
];

/// Whether this system can be asked for the most memory a process has held:
/// Linux and Windows can, and the tests of it are skipped elsewhere, saying
/// so.
fn peak_measurable(test: &str) -> bool {
    let measurable = cfg!(any(target_os = "linux", windows));
    if !measurable {
        eprintln!("{test}: SKIPPED, the memory of a process cannot be asked for on this system");
    }
    measurable
}

/// A command of [`LONG_RUNS`] over a stream that is a fixture over and over.
type LongRun = (&'static str, &'static [&'static str], &'static [i32]);

/// Runs every command of `runs` over its fixture over and over, `length`
/// bytes of it written from here as the command reads it, and holds what each
/// process held at its most to [`PEAK`]. `together` starts them all at once,
/// each with a thread of its own to write into it: the most a process held is
/// its own, whatever runs beside it, and the runs take the time of the
/// longest. A run whose memory could not be asked for says so; a call none of
/// whose runs could be measured fails, so that the bound is never held by
/// nothing having been measured.
fn held_within_the_bound(runs: &[LongRun], length: usize, together: bool) {
    let run = |&(name, args, _): &LongRun| {
        let once = std::fs::read(fixture(name)).unwrap();
        piped_with_peak(args, |to| {
            let mut written = 0;
            while written < length {
                // a command that refused the stream has stopped reading
                if to.write_all(&once).is_err() {
                    break;
                }
                written += once.len();
            }
        })
    };
    let ended: Vec<(Output, Option<u64>)> = if together {
        std::thread::scope(|scope| {
            let running: Vec<_> = runs.iter().map(|r| scope.spawn(move || run(r))).collect();
            running
                .into_iter()
                .map(|r| r.join().expect("a run"))
                .collect()
        })
    } else {
        runs.iter().map(run).collect()
    };
    let mut measured = 0;
    for (&(name, args, codes), (out, peak)) in runs.iter().zip(ended) {
        let at = format!("{args:?} of {name}");
        assert!(
            out.status.code().is_some_and(|c| codes.contains(&c)),
            "{at}: {:?} {}",
            out.status,
            text(&out.stderr)
        );
        let Some(peak) = peak else {
            eprintln!("{at}: NOT MEASURED, the memory of the process could not be asked for");
            continue;
        };
        measured += 1;
        eprintln!("{at}: {:.1} MiB at most", peak as f64 / f64::from(1 << 20));
        assert!(peak <= PEAK, "{at}: {} MiB at most", peak >> 20);
    }
    assert!(
        measured > 0,
        "the memory of no run could be measured, and nothing is held to the bound"
    );
}

/// The command of [`LONG_RUNS`] over `name` that `args` begins.
fn long_run(name: &'static str, first: &[&str]) -> LongRun {
    let (args, codes) = LONG_RUNS
        .into_iter()
        .find(|(args, _)| args.starts_with(first))
        .expect("a run");
    (name, args, codes)
}

/// A stream half as long again as the bound, piped in, does not make a report
/// command hold it: what the process holds at its most stays within [`PEAK`].
/// Over a TrueHD stream `verify --decode`, the scan of `verify` with the
/// decodes beside it, and `emdf`, a walk with the checks of `verify` beside
/// it; over an E-AC-3 one, whose frames a build without optimisation parses
/// some ten times slower, `info`. The other commands lend their units to the
/// same pass and are left to the test of every command. The three run at
/// once, so that the test takes the time of the longest, some twenty seconds
/// in such a build. Until round 5 the stream was read whole first, and `info`
/// of 160 MiB held 182 MiB.
#[test]
fn a_long_stream_piped_into_a_report_is_not_held_whole() {
    if !peak_measurable("a_long_stream_piped_into_a_report_is_not_held_whole") {
        return;
    }
    let runs = [
        long_run("truehd-51-88k.thd", &["verify", "--json", "--decode"]),
        long_run("truehd-51-88k.thd", &["emdf"]),
        long_run("authored-scene.ec3", &["info"]),
    ];
    held_within_the_bound(&runs, 96 << 20, true);
}

/// Round 10: an object output reads standard input as it arrives, and
/// holds no more of it than a report does; round 11: so does a render, to a
/// layout rendered as it is and to a downmix, which reads ahead for the
/// stream's warp mode. The stream is a scene followed by 80 MiB of bytes
/// that form no unit: cheap to decode, and more than the bound, which a
/// stream taken into memory whole (every object output until round 10,
/// every render until round 11) cannot stay within. The output is that of
/// the file of the same bytes.
#[test]
fn a_long_stream_piped_into_an_object_output_is_not_held_whole() {
    if !peak_measurable("a_long_stream_piped_into_an_object_output_is_not_held_whole") {
        return;
    }
    let dir = temp("objects-long");
    let scene = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let mut long = scene.clone();
    long.resize(scene.len() + (80 << 20), 0);
    let file = dir.join("long.mlp");
    std::fs::write(&file, &long).unwrap();
    for output in [
        ["--format", "damf"],
        ["--format", "adm"],
        ["--render", "7.1.4"],
        ["--render", "5.1"],
    ] {
        // an object output is named without its extension, a render with it
        let name = if output[0] == "--render" {
            "out.wav"
        } else {
            "out"
        };
        let target = |side: &str| dir.join(side).join(name).to_str().unwrap().to_string();
        let (pipe, peak) = piped_with_peak(
            &[&["decode", "-", "-o", &target("pipe")][..], &output].concat(),
            |to| {
                let _ = to.write_all(&long);
            },
        );
        let by_file = oadec(
            &[
                &["decode", file.to_str().unwrap(), "-o", &target("file")][..],
                &output,
            ]
            .concat(),
        );
        let at = format!("{output:?} of a scene and 80 MiB after it");
        assert_eq!(pipe.status.code(), by_file.status.code(), "{at}");
        assert_eq!(pipe.status.code(), Some(7), "{at}: {}", text(&pipe.stderr));
        let mut written: Vec<String> = std::fs::read_dir(dir.join("file"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        written.sort();
        assert!(!written.is_empty(), "{at}");
        for name in &written {
            assert!(
                std::fs::read(dir.join("file").join(name)).unwrap()
                    == std::fs::read(dir.join("pipe").join(name)).unwrap(),
                "{at}: {name} differs"
            );
        }
        let peak = peak.expect("the memory of the process");
        eprintln!("{at}: {:.1} MiB at most", peak as f64 / f64::from(1 << 20));
        assert!(peak <= PEAK, "{at}: {} MiB at most", peak >> 20);
        for side in ["file", "pipe"] {
            std::fs::remove_dir_all(dir.join(side)).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// [`a_long_stream_piped_into_a_report_is_not_held_whole`], every command
/// over both streams, each two and a half times the bound: some ten minutes
/// in a build without optimisation, so it is run by hand.
#[test]
#[ignore = "about ten minutes in a debug build: every report command over 160 MiB of each codec"]
fn every_report_of_a_long_stream_piped_in_is_held_within_the_bound() {
    if !peak_measurable("every_report_of_a_long_stream_piped_in_is_held_within_the_bound") {
        return;
    }
    let runs: Vec<LongRun> = ["truehd-51-88k.thd", "authored-scene.ec3"]
        .into_iter()
        .flat_map(|name| LONG_RUNS.map(|(args, codes)| (name, args, codes)))
        .collect();
    held_within_the_bound(&runs, 160 << 20, false);
}

/// [`every_report_of_a_long_stream_piped_in_is_held_within_the_bound`] of a
/// stream of a feature's length, which no fixture is: the file `OADEC_LONG_STREAM` names
/// is copied into the pipe as the command reads it, and never held here.
#[test]
#[ignore = "media: OADEC_LONG_STREAM names a stream of gigabytes"]
fn a_feature_length_stream_piped_into_a_report_is_not_held_whole() {
    let path = std::env::var_os("OADEC_LONG_STREAM")
        .expect("OADEC_LONG_STREAM names the stream this test reads");
    for (args, codes) in LONG_RUNS {
        let began = std::time::Instant::now();
        let (out, peak) = piped_with_peak(args, |to| {
            let mut from = std::fs::File::open(&path).expect("the stream");
            // a command that refused the stream has stopped reading
            let _ = std::io::copy(&mut from, to);
        });
        assert!(
            out.status.code().is_some_and(|c| codes.contains(&c)),
            "{args:?}: {:?} {}",
            out.status,
            text(&out.stderr)
        );
        let peak = peak.expect("the memory of the process");
        eprintln!(
            "{args:?}: {:.1} MiB at most, {:.1} s, exit {:?}",
            peak as f64 / f64::from(1 << 20),
            began.elapsed().as_secs_f64(),
            out.status.code()
        );
        assert!(peak <= PEAK, "{args:?}: {} MiB at most", peak >> 20);
    }
}

/// A stream whose writer stopped inside a unit is judged as the file that
/// ends there: the same report, the same exit code (7 where the bytes after
/// the last whole unit count against it). What holds today, with the stream
/// read whole, holds once it is read as it comes.
#[test]
fn a_stream_cut_off_in_a_pipe_is_judged_as_the_file_it_ends_in() {
    let dir = temp("cut");
    for name in [
        "truehd-51-88k.thd",
        "authored-scene.mlp",
        "authored-scene.ec3",
    ] {
        let once = std::fs::read(fixture(name)).unwrap();
        let bytes = once.repeat((1 << 20) / once.len() + 1);
        let cut = &bytes[..bytes.len() / 2 + 17];
        let file = dir.join(format!("cut-{name}"));
        std::fs::write(&file, cut).unwrap();
        let file = file.to_str().unwrap();
        let mut judged = 0;
        for command in [
            vec!["info", "--json"],
            vec!["verify", "--json"],
            vec!["emdf", "--json"],
            vec!["oamd", "--json"],
        ] {
            let (mut of_file, mut of_pipe) = (command.clone(), command.clone());
            of_file.push(file);
            of_pipe.push("-");
            let (by_file, by_pipe) = (oadec(&of_file), piped(&of_pipe, cut));
            let at = format!("{command:?} {name}");
            assert_eq!(by_pipe.status.code(), by_file.status.code(), "{at}");
            assert_eq!(report(&by_pipe, file), report(&by_file, file), "{at}");
            assert_eq!(lines(&by_pipe.stderr, file), lines(&by_file.stderr, file));
            judged += usize::from(by_file.status.code() == Some(7));
        }
        // verify at least calls a stream cut inside a unit unclean
        assert!(judged >= 1, "{name}: nothing was judged unclean");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// What a command printed in text on one of its outputs, with `<stdin>`
/// where the path of the file stood, and without the line that says how long
/// the run took. Every other byte is kept.
fn timeless(bytes: &[u8], path: &str) -> String {
    let mut kept = String::new();
    for line in text(bytes).lines() {
        if line.to_ascii_lowercase().starts_with("speed:") {
            continue;
        }
        kept.push_str(&line.replace(path, STDIN));
        kept.push('\n');
    }
    kept
}

/// `<stdin>` for every string of a report in JSON that is the path.
fn renamed(value: &mut Value, path: &str) {
    match value {
        Value::Object(map) => map.values_mut().for_each(|v| renamed(v, path)),
        Value::Array(items) => items.iter_mut().for_each(|v| renamed(v, path)),
        Value::String(s) if s == path => *s = STDIN.to_string(),
        _ => {}
    }
}

/// Gives `into` the clock of `from`: the number of every `seconds` and
/// `realtime_factor` that both reports have at the same place. Nothing else
/// is touched, so two reports that are then equal differ in nothing else.
fn clocked_as(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in into.iter_mut() {
                let Some(theirs) = from.get(key) else {
                    continue;
                };
                if matches!(key.as_str(), "seconds" | "realtime_factor")
                    && value.is_number()
                    && theirs.is_number()
                {
                    *value = theirs.clone();
                } else {
                    clocked_as(value, theirs);
                }
            }
        }
        (Value::Array(into), Value::Array(from)) => {
            for (value, theirs) in into.iter_mut().zip(from) {
                clocked_as(value, theirs);
            }
        }
        _ => {}
    }
}

/// A run of a stream piped in told what the run of its file told: the same
/// exit code, and on each output the same text but for the name and the
/// line of the clock, or, where an output is a report in JSON, the same
/// report but for the name and the numbers of the clock.
fn told_alike(by_pipe: &Output, by_file: &Output, path: &str, at: &str) {
    assert_eq!(by_pipe.status.code(), by_file.status.code(), "{at}");
    for (pipe, file, which) in [
        (&by_pipe.stdout, &by_file.stdout, "stdout"),
        (&by_pipe.stderr, &by_file.stderr, "stderr"),
    ] {
        let reports = (
            serde_json::from_slice::<Value>(pipe),
            serde_json::from_slice::<Value>(file),
        );
        if let (Ok(mut pipe), Ok(mut file)) = reports {
            renamed(&mut file, path);
            clocked_as(&mut pipe, &file);
            assert_eq!(pipe, file, "{at}: {which}");
        } else {
            assert_eq!(timeless(pipe, path), timeless(file, path), "{at}: {which}");
        }
    }
}

/// A stream longer than one read of four megabytes, piped in, is told what
/// its file is told, byte for byte but for the name and the clock: the read
/// that ends inside a unit and the next that goes on with it frame the units
/// a file of the stream is framed into, for TrueHD and for E-AC-3, whose
/// syncframes are cut where the reads of a file would cut them.
#[test]
fn a_stream_longer_than_a_read_piped_in_is_told_what_its_file_is_told() {
    let dir = temp("longer");
    for name in ["truehd-51-88k.thd", "authored-scene.ec3"] {
        let once = std::fs::read(fixture(name)).unwrap();
        // six megabytes and a part of a unit: the first read of four ends
        // inside a unit, and the stream ends inside one
        let mut bytes = once.repeat((6 << 20) / once.len() + 2);
        bytes.truncate(bytes.len() - once.len() / 3 - 7);
        assert!(bytes.len() > 6 << 20);
        let file = dir.join(format!("long-{name}"));
        std::fs::write(&file, &bytes).unwrap();
        let file = file.to_str().unwrap();
        for command in [
            vec!["verify", "--json"],
            vec!["verify"],
            vec!["emdf", "--json"],
        ] {
            let (mut of_file, mut of_pipe) = (command.clone(), command.clone());
            of_file.push(file);
            of_pipe.push("-");
            let (by_file, by_pipe) = (oadec(&of_file), piped(&of_pipe, &bytes));
            let at = format!("{command:?} {name}");
            told_alike(&by_pipe, &by_file, file, &at);
            assert!(!by_file.stdout.is_empty(), "{at}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The options of `verify`, and the ones a codec refuses, end a run of a
/// stream piped in as they end a run of its file: with the same exit code
/// and the same words, and `--trace-fifo` with the same trace.
#[test]
fn the_options_of_verify_and_their_refusals_are_those_of_a_file() {
    let dir = temp("options");
    let trace = dir.join("trace.csv");
    let trace_name = trace.to_str().unwrap().to_string();
    // a stream cut short has findings for the limits to list
    let truehd = std::fs::read(fixture("truehd-51-88k.thd")).unwrap();
    let cut = dir.join("cut.thd");
    std::fs::write(&cut, &truehd[..truehd.len() / 2 + 17]).unwrap();
    let mut asked = 0;
    for path in [
        fixture("truehd-51-88k.thd"),
        cut,
        fixture("authored-scene.ec3"),
    ] {
        let name = path.to_str().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        for options in [
            vec!["--census"],
            vec!["--trace-fifo", &trace_name],
            vec!["--require-disc", "bd"],
            vec!["--require-disc", "dvda"],
            vec!["--programme", "1"],
            vec!["--fail-on", "warning"],
            vec!["--fail-on", "info"],
            vec!["--max-per-rule", "0"],
            vec!["--max-per-rule", "1"],
        ] {
            for json in [false, true] {
                let mut command = vec!["verify"];
                command.extend(&options);
                if json {
                    command.push("--json");
                }
                let (mut of_file, mut of_pipe) = (command.clone(), command.clone());
                of_file.push(name);
                of_pipe.push("-");
                let _ = std::fs::remove_file(&trace);
                let by_file = oadec(&of_file);
                let traced = std::fs::read(&trace).ok();
                let _ = std::fs::remove_file(&trace);
                let by_pipe = piped(&of_pipe, &bytes);
                let at = format!("{command:?} {name}");
                told_alike(&by_pipe, &by_file, name, &at);
                assert_eq!(std::fs::read(&trace).ok(), traced, "{at}: the trace");
                asked += 1;
            }
        }
    }
    assert_eq!(asked, 3 * 9 * 2);
    std::fs::remove_dir_all(&dir).ok();
}
