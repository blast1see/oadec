//! An AC-3 family stream whose sampling frequency changes: no file holds two
//! rates. The output ends at the change, or, under `--on-layout-change split`,
//! goes on in a new file, and each part is what its frames alone decode to. A
//! damaged frame is no such change, and a change is no damage.
//!
//! The streams are laid end to end from the recipes of `oadec-synth` (AC-3)
//! and from fixtures (E-AC-3); the JOC one is a fixture whose second half
//! says another rate.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::{FrameHeader, StreamType, repair::fix_crcs};
use serde_json::Value;

const RATES: [u32; 3] = [48_000, 44_100, 32_000];

/// `oadec` with `args`, given `stdin` where the input is `-`.
fn oadec(args: &[&str], stdin: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    std::thread::scope(|scope| {
        if let Some(bytes) = stdin {
            let mut input = child.stdin.take().unwrap();
            // a decode that has ended reads no more
            scope.spawn(move || drop(input.write_all(bytes)));
        }
        child.wait_with_output().expect("ran")
    })
}

fn said(ran: &Output) -> String {
    String::from_utf8_lossy(&ran.stderr).replace("\r\n", "\n")
}

/// An empty folder of its own for a test.
fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-rate-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    let of = |folder: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(folder)
            .join(name)
    };
    std::fs::read(of("tests/fixtures"))
        .or_else(|_| std::fs::read(of("../oadec-eac3/tests/fixtures")))
        .expect("the fixture")
}

fn ac3(rate: u32) -> Vec<u8> {
    let name = match rate {
        48_000 => "ac3-plain",
        44_100 => "ac3-delta-44100",
        _ => "ac3-delta-32000",
    };
    let recipe = oadec_synth::ac3_recipe::AC3_RECIPES
        .iter()
        .find(|r| r.name == name)
        .expect("the recipe");
    recipe.stream().expect("the recipe writes its stream").bytes
}

fn eac3(rate: u32) -> Vec<u8> {
    fixture(&format!("eac3-20-{rate}.ec3"))
}

fn frames(stream: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut rest = stream;
    while !rest.is_empty() {
        let header = FrameHeader::parse(rest).expect("frames");
        let (frame, next) = rest.split_at(header.frame_bytes);
        out.push(frame);
        rest = next;
    }
    out
}

/// The syncframes of `stream`, `change` made to those it is given by number.
fn with_frames(stream: &[u8], mut change: impl FnMut(usize, &mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, frame) in frames(stream).into_iter().enumerate() {
        let mut frame = frame.to_vec();
        change(i, &mut frame);
        out.append(&mut frame);
    }
    out
}

/// Makes an E-AC-3 or AC-3 frame say 44.1 kHz where it said 48.
fn say_44100(frame: &mut [u8]) {
    assert_eq!(frame[4] >> 6, 0, "48 kHz");
    frame[4] |= 0x40;
}

/// A JOC fixture whose frames say 44.1 kHz from half of its groups, or from
/// `group`, and the byte that begins at.
fn joc(name: &str, group: Option<usize>) -> (Vec<u8>, usize) {
    let whole = fixture(name);
    let all = frames(&whole);
    let independent =
        |f: &[u8]| FrameHeader::parse(f).unwrap().stream_type != StreamType::Dependent;
    let groups = all.iter().filter(|f| independent(f)).count();
    let from = (0..all.len())
        .filter(|&i| independent(all[i]))
        .nth(group.unwrap_or(groups / 2))
        .unwrap();
    let at = all[..from].iter().map(|f| f.len()).sum();
    let stream = with_frames(&whole, |i, frame| {
        if i >= from {
            say_44100(frame);
            // an AC-3 core of the same code is longer at the lower rate
            let long = FrameHeader::parse(frame).unwrap().frame_bytes;
            frame.resize(long, 0);
            fix_crcs(frame).unwrap();
        }
    });
    (stream, at)
}

/// Damages the checksum of a frame, and nothing it says.
fn strike(frame: &mut [u8]) {
    *frame.last_mut().unwrap() ^= 1;
}

/// Channels, rate and `data` of a WAVE file.
#[derive(Clone, PartialEq)]
struct Wave(u16, u32, Vec<u8>);

impl std::fmt::Debug for Wave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ch, {} Hz, {} bytes", self.0, self.1, self.2.len())
    }
}

fn wave(file: &Path) -> Wave {
    let bytes = std::fs::read(file).expect("written");
    let (mut at, mut fmt) = (12, None);
    loop {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..at + 8 + size];
        match &bytes[at..at + 4] {
            b"fmt " => fmt = Some(body),
            b"data" => {
                let fmt = fmt.expect("a fmt chunk");
                return Wave(
                    u16::from_le_bytes([fmt[2], fmt[3]]),
                    u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
                    body.to_vec(),
                );
            }
            _ => {}
        }
        at += 8 + size + size % 2;
    }
}

/// The parts a decode of `stream` with `args` writes, and the run. A decode
/// that stopped before the end of the stream has the name of partial output,
/// and no other has it.
fn parts(dir: &Path, stream: &[u8], args: &[&str], pipe: bool) -> (Vec<Wave>, Output) {
    let input = dir.join("in.bin");
    std::fs::write(&input, stream).unwrap();
    let out = dir.join("out.wav");
    let from = if pipe { "-" } else { path(&input) };
    let all = [
        &["decode", from, "--format", "wav"],
        args,
        &["-o", path(&out)],
    ]
    .concat();
    let ran = oadec(&all, pipe.then_some(stream));
    let stopped = said(&ran).contains("stopped at frame group");
    let mark = if stopped { ".partial" } else { "" };
    let mut waves = Vec::new();
    for n in 1.. {
        let file = if n == 1 {
            dir.join(format!("out{mark}.wav"))
        } else {
            dir.join(format!("out.{n:03}{mark}.wav"))
        };
        if !file.exists() {
            break;
        }
        waves.push(wave(&file));
        std::fs::remove_file(file).unwrap();
    }
    let left = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .find(|name| name.starts_with("out"));
    assert_eq!(left, None, "{}", said(&ran));
    (waves, ran)
}

/// The one part a decode of `stream` that ends clean writes.
fn alone(dir: &Path, stream: &[u8], args: &[&str]) -> Wave {
    let (mut waves, ran) = parts(dir, stream, args, false);
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    assert_eq!(waves.len(), 1);
    waves.remove(0)
}

fn verify(dir: &Path, stream: &[u8]) -> (Value, Option<i32>) {
    let input = dir.join("verify.bin");
    std::fs::write(&input, stream).unwrap();
    let ran = oadec(&["verify", "--json", path(&input)], None);
    let json = serde_json::from_slice(&ran.stdout).expect("JSON");
    (json, ran.status.code())
}

/// What `verify` found under `program.rate_change`: how many, and where the
/// first is.
fn rate_changes(verified: &Value) -> Option<(u64, u64)> {
    let rules = verified["diagnostics"]["rules"].as_array();
    let found = rules
        .expect("the rules")
        .iter()
        .find(|r| r["id"] == "program.rate_change")?;
    Some((
        found["count"].as_u64().expect("a count"),
        found["first"]["offset"].as_u64().expect("a byte"),
    ))
}

/// Each of the six changes between the three rates, in AC-3 and in E-AC-3,
/// from a file and from a pipe: one file at the first rate, or one a rate, and
/// each is the samples its frames alone decode to, header included.
#[test]
fn no_file_holds_two_sampling_frequencies() {
    let dir = temp("all");
    for (codec, of) in [("ac3", ac3 as fn(u32) -> Vec<u8>), ("eac3", eac3)] {
        for (a, b) in RATES
            .iter()
            .flat_map(|&a| RATES.iter().map(move |&b| (a, b)))
            .filter(|(a, b)| a != b)
        {
            let (first, second) = (of(a), of(b));
            let (one, two) = (alone(&dir, &first, &[]), alone(&dir, &second, &[]));
            assert_eq!((one.1, two.1), (a, b));
            let stream = [first.clone(), second].concat();
            for pipe in [false, true] {
                for policy in ["", "stop", "fixed", "split"] {
                    let what = format!("{codec} {a} to {b} Hz, pipe {pipe}, '{policy}'");
                    let args = ["--on-layout-change", policy];
                    let args = if policy.is_empty() {
                        &[][..]
                    } else {
                        &args[..]
                    };
                    let (got, ran) = parts(&dir, &stream, args, pipe);
                    // a change that was followed is no fault of what was written
                    let code = if policy == "split" { 0 } else { 7 };
                    assert_eq!(ran.status.code(), Some(code), "{what}: {}", said(&ran));
                    if policy == "split" {
                        assert_eq!(got.len(), 2, "{what}");
                        assert!(got[1] == two, "{what}: {:?}, not {two:?}", got[1]);
                    } else {
                        assert_eq!(got.len(), 1, "{what}");
                        assert!(
                            said(&ran).contains(&format!(
                                "stopped at frame group {} (byte {}): the sampling frequency \
                                 changed from {a} Hz to {b} Hz; {} samples written",
                                frames(&first).len(),
                                first.len(),
                                one.2.len() / 4 / usize::from(one.0)
                            )),
                            "{what}: {}",
                            said(&ran)
                        );
                    }
                    assert!(got[0] == one, "{what}: {:?}, not {one:?}", got[0]);
                }
            }
            let ran = oadec(
                &["decode", "-", "--format", "pcm", "-o", "-"],
                Some(&stream),
            );
            assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
            assert!(
                ran.stdout == one.2,
                "{codec} {a} to {b} Hz to standard output"
            );

            let (json, code) = verify(&dir, &stream);
            assert_eq!(code, Some(7));
            assert_eq!(rate_changes(&json), Some((1, first.len() as u64)));
            // each sample lasts what it does at its own rate
            let lasts = |w: &Wave| (w.2.len() / 4 / usize::from(w.0)) as f64 / f64::from(w.1);
            let duration = json["duration"].as_f64().expect("a duration");
            assert!((duration - lasts(&one) - lasts(&two)).abs() < 1e-9);
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// There and back again: three parts, the groups numbered through, and the
/// report names both changes with the rates before and after.
#[test]
fn a_rate_that_comes_back_begins_a_third_part() {
    let dir = temp("back");
    let (x, y) = (eac3(48_000), eac3(32_000));
    let stream = [&x[..], &y, &x].concat();
    let report = dir.join("report.json");
    let args = ["--on-layout-change", "split", "--report", path(&report)];
    let (got, ran) = parts(&dir, &stream, &args, false);
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    let text = String::from_utf8_lossy(&ran.stdout);
    assert!(!text.contains("program.rate_change"), "{text}");
    let (at_48, at_32) = (alone(&dir, &x, &[]), alone(&dir, &y, &[]));
    assert!(got[0] == at_48 && got[1] == at_32 && got[2] == at_48 && got.len() == 3);
    let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(
        (&report["verdict"], &report["exit_code"]),
        (&Value::from("clean"), &Value::from(0))
    );
    assert!(report["first_problem"].is_null(), "{report}");
    assert_eq!(report["findings"].as_array().map(Vec::len), Some(0));
    let events = report["events"].as_array().unwrap();
    assert!(events.iter().all(|e| e["event"] != "finding"), "{report}");
    let changes: Vec<_> = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "config_change")
        .map(|e| {
            assert_eq!(e["what"], "the sampling frequency");
            [
                &e["unit"],
                &e["byte_offset"],
                &e["old_rate"],
                &e["new_rate"],
            ]
            .map(|v| v.as_u64().unwrap_or_else(|| panic!("{e}")))
        })
        .collect();
    let (n, len) = (frames(&x).len() as u64, x.len() as u64);
    let back = (x.len() + y.len()) as u64;
    assert_eq!(
        changes,
        [[n, len, 48_000, 32_000], [2 * n, back, 32_000, 48_000]]
    );
    let (json, _) = verify(&dir, &stream);
    assert_eq!(rate_changes(&json), Some((2, len)));
    std::fs::remove_dir_all(&dir).ok();
}

/// One damaged frame that says another rate changes nothing: neither the
/// header alone, nor a frame under either policy for a failed checksum, nor a
/// frame of AC-3, whose length goes with its rate.
#[test]
fn a_damaged_frame_is_no_change_of_rate() {
    let dir = temp("damaged");
    for (codec, whole) in [("ac3", ac3(48_000)), ("eac3", eac3(48_000))] {
        let sound = alone(&dir, &whole, &[]);
        let stream = with_frames(&whole, |i, frame| {
            if i == 3 {
                say_44100(frame);
            }
        });
        for policy in ["conceal", "decode"] {
            for change in ["stop", "split"] {
                let args = ["--on-crc-error", policy, "--on-layout-change", change];
                for pipe in [false, true] {
                    let what = format!("{codec} {policy} {change} pipe {pipe}");
                    let (got, ran) = parts(&dir, &stream, &args, pipe);
                    assert_eq!(ran.status.code(), Some(7), "{what}: {}", said(&ran));
                    assert_eq!(got.len(), 1, "{what}");
                    assert_eq!((got[0].0, got[0].1), (sound.0, 48_000), "{what}");
                    if codec == "eac3" {
                        assert_eq!(got[0].2.len(), sound.2.len(), "{what}");
                    }
                    assert!(!said(&ran).contains("sampling frequency"), "{what}");
                }
            }
        }
        let (json, code) = verify(&dir, &stream);
        assert_eq!((code, rate_changes(&json)), (Some(7), None), "{codec}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Another programme at another rate, which the standard does not allow
/// beside the first, is no change of the one decoded, whichever that is.
#[test]
fn another_programme_does_not_change_the_rate() {
    let dir = temp("programme");
    let (x, y) = (eac3(48_000), eac3(44_100));
    let second = with_frames(&y, |_, frame| {
        // substreamid 1
        frame[2] |= 1 << 3;
        fix_crcs(frame).unwrap();
    });
    let both = frames(&x).into_iter().zip(frames(&second));
    let stream: Vec<u8> = both.flat_map(|(a, b)| [a, b].concat()).collect();
    for (args, rate) in [(&[][..], 48_000), (&["--programme", "1"], 44_100)] {
        let (got, ran) = parts(&dir, &stream, args, false);
        assert!(!said(&ran).contains("sampling frequency"), "{}", said(&ran));
        assert!(got == [alone(&dir, &eac3(rate), &[])], "{rate}: {got:?}");
    }
    assert_eq!(rate_changes(&verify(&dir, &stream).0), None);
    std::fs::remove_dir_all(&dir).ok();
}

/// A change beside a damaged frame. The last frame before it is concealed as
/// it is where the stream ends with it; the first after it cannot say that
/// the rate changed, and the one behind it does.
#[test]
fn a_change_is_found_beside_a_damaged_frame() {
    let dir = temp("beside");
    let (x, y) = (eac3(48_000), eac3(44_100));
    let n = frames(&x).len();
    let struck = |stream: &[u8], which: usize| {
        with_frames(stream, |i, frame| {
            if i == which {
                strike(frame);
            }
        })
    };
    let split = ["--on-layout-change", "split"];

    let before = struck(&x, n - 1);
    let (want, _) = parts(&dir, &before, &[], false);
    let (got, ran) = parts(&dir, &[&before[..], &y].concat(), &split, false);
    assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
    assert!(got.len() == 2 && got[0] == want[0] && got[1] == alone(&dir, &y, &[]));

    // what a failed checksum is taken for is the same in every part
    let within = struck(&y, 3);
    let stream = [&x[..], &within].concat();
    let [concealed, decoded] = ["conceal", "decode"].map(|policy| {
        let args = ["--on-crc-error", policy];
        let (mut want, _) = parts(&dir, &within, &args, false);
        let (got, _) = parts(&dir, &stream, &[&args[..], &split].concat(), false);
        assert!(got.len() == 2 && got[1] == want[0], "{policy}: {got:?}");
        want.remove(0)
    });
    assert!(concealed != decoded);

    let after = struck(&y, 0);
    let stream = [&x[..], &after].concat();
    let (got, _) = parts(&dir, &stream, &split, false);
    assert_eq!(got.len(), 2);
    assert_eq!((got[0].1, got[1].1), (48_000, 44_100));
    let group = 1536 * 2 * 4;
    assert_eq!(
        (got[0].2.len(), got[1].2.len()),
        ((n + 1) * group, (n - 1) * group)
    );
    let second = x.len() + frames(&y)[0].len();
    let (json, _) = verify(&dir, &stream);
    assert_eq!(rate_changes(&json), Some((1, second as u64)));
    std::fs::remove_dir_all(&dir).ok();
}

/// The files of a folder and what they hold.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| {
            let f = f.unwrap();
            let name = f.file_name().into_string().unwrap();
            (name, std::fs::read(f.path()).unwrap())
        })
        .collect();
    all.sort();
    all
}

const OBJECTS: [&[&str]; 4] = [
    &["--format", "damf"],
    &["--format", "adm"],
    &["--render", "5.1"],
    &["--render", "2.0", "--split-mono"],
];

/// The files an object output or a render of `bytes` writes, its exit code
/// and what it says. What stopped before the end of the stream has the name of
/// partial output, and no other file has it; it is given without, also in the
/// header of a DAMF set, which names the files.
#[allow(clippy::type_complexity)]
fn objects(
    dir: &Path,
    bytes: &[u8],
    args: &[&str],
    pipe: bool,
) -> (Vec<(String, Vec<u8>)>, Option<i32>, String) {
    let (input, to) = (dir.join("in.ec3"), dir.join("to"));
    let _ = std::fs::remove_dir_all(&to);
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(&input, bytes).unwrap();
    let from = if pipe { "-" } else { path(&input) };
    let out = to.join("o.wav");
    let ran = oadec(
        &[&["decode", from], args, &["-o", path(&out)]].concat(),
        pipe.then_some(bytes),
    );
    let text = said(&ran);
    let mut written = files(&to);
    let stopped = text.contains("stopped at frame group");
    for (name, held) in &mut written {
        if name.ends_with(".atmos") {
            let header = String::from_utf8(std::mem::take(held)).unwrap();
            assert_eq!(
                header.matches(".partial.").count(),
                2 * usize::from(stopped)
            );
            *held = header.replace(".partial", "").into_bytes();
        }
        let whole = name.replace(".partial", "");
        assert_eq!(*name != whole, stopped, "{name}: {text}");
        *name = whole;
    }
    (written, ran.status.code(), text)
}

/// An object output ends at the change with what the frames before it alone
/// give, byte for byte, and the summary's duration is that of what was
/// written; a damaged frame that says another rate ends nothing.
#[test]
fn an_object_output_ends_where_the_sampling_frequency_changes() {
    let dir = temp("objects");
    let run = |bytes: &[u8], args: &[&str], pipe: bool| objects(&dir, bytes, args, pipe);
    let duration = |text: &str| {
        let line = text
            .lines()
            .find(|l| l.contains("(0:00:"))
            .map(str::to_owned);
        let line = line.unwrap_or_else(|| panic!("a duration: {text}"));
        let from = line.find("(0:00:").unwrap();
        line[from..].split(')').next().unwrap().to_owned()
    };
    let whole = fixture("authored-scene.ec3");
    let damaged = with_frames(&whole, |i, frame| {
        if i == 4 {
            say_44100(frame);
        }
    });
    // in the middle, behind the first group and before the last, and with a
    // dependent substream
    let scene = frames(&whole).len();
    for (name, group) in [
        ("authored-scene.ec3", Some(1)),
        ("authored-scene.ec3", Some(scene - 1)),
        ("joc-512-tones.ec3", None),
    ] {
        let (stream, at) = joc(name, group);
        let args = ["--format", "damf"];
        let (want, got) = (run(&stream[..at], &args, false), run(&stream, &args, false));
        assert_eq!((want.1, got.1), (Some(0), Some(7)), "{name}: {}", got.2);
        assert!(!want.0.is_empty() && got.0 == want.0, "{name} {group:?}");
    }
    let (stream, at) = joc("authored-scene.ec3", None);
    for args in OBJECTS {
        let (want, code, text) = run(&stream[..at], args, false);
        assert_eq!(code, Some(0), "{args:?}: {text}");
        assert!(!want.is_empty());
        let lasts = duration(&text);
        for pipe in [false, true] {
            let (got, code, text) = run(&stream, args, pipe);
            assert_eq!(code, Some(7), "{args:?}: {text}");
            assert!(got == want, "{args:?}, pipe {pipe}");
            assert!(
                text.contains("the sampling frequency changed from 48000 Hz to 44100 Hz"),
                "{args:?}: {text}"
            );
            assert_eq!(duration(&text), lasts, "{args:?}");
        }
        let (sound, _, _) = run(&whole, args, false);
        let (got, code, text) = run(&damaged, args, false);
        assert_eq!(code, Some(7), "{args:?}: {text}");
        assert!(!text.contains("sampling frequency"), "{args:?}: {text}");
        let lengths = |f: &[(String, Vec<u8>)]| {
            let audio = f.iter().filter(|f| !f.0.ends_with("metadata"));
            audio.map(|f| f.1.len()).max()
        };
        assert_eq!(lengths(&got), lengths(&sound), "{args:?}");
    }
    // nor does one that is decoded all the same give the summary its rate
    let last = frames(&whole).len() - 1;
    let damaged = with_frames(&whole, |i, frame| {
        if i == last {
            say_44100(frame);
        }
    });
    let args = ["--format", "damf", "--on-crc-error", "decode"];
    let [sound, got] = [&whole, &damaged].map(|bytes| run(bytes, &args, false));
    assert_eq!((sound.1, got.1), (Some(0), Some(7)), "{}", got.2);
    assert_eq!(duration(&got.2), duration(&sound.2));
    std::fs::remove_dir_all(&dir).ok();
}

/// Sixteen frame groups of the 7.1 fixture, its dependent substream in those
/// `dependent` says.
fn seven_one(dependent: impl Fn(usize) -> bool) -> Vec<u8> {
    let whole = fixture("eac3-71-tones.ec3");
    let mut out = Vec::new();
    for (g, group) in frames(&whole).chunks(2).take(16).enumerate() {
        out.extend_from_slice(group[0]);
        if dependent(g) {
            out.extend_from_slice(group[1]);
        }
    }
    out
}

/// Under `--core-only` the core is what may change. A programme that loses
/// or gains its dependent substream around the same core goes on in one file; a
/// core that loses channels a dependent brings back, in a programme that
/// keeps all of them, ends the output or begins a part.
#[test]
fn a_core_is_split_where_its_own_channels_change() {
    let dir = temp("core");
    let core = |policy: &str, stream: &[u8]| {
        let args = ["--core-only", "--on-layout-change", policy];
        let (got, ran) = parts(&dir, stream, &args, false);
        (got, ran.status.code(), said(&ran))
    };
    // what the report says: the exit code, the first problem, the findings,
    // and the events that are findings of a layout, by their byte; the text
    // on standard output has the rule where they are any
    let told = |stream: &[u8], policy: &str| {
        let input = dir.join("in.bin");
        std::fs::write(&input, stream).unwrap();
        let args = ["--core-only", "--on-layout-change", policy];
        let to = dir.join("told.wav");
        let run = |more: &[&str]| {
            let ends = ["-o", path(&to)];
            oadec(
                &[
                    &["decode", path(&input), "--format", "wav"],
                    &args[..],
                    more,
                    &ends,
                ]
                .concat(),
                None,
            )
        };
        let json: Value = serde_json::from_slice(&run(&["--json"]).stdout).expect("JSON");
        let events = json["events"].as_array().unwrap();
        let layouts: Vec<u64> = events
            .iter()
            .filter(|e| e["event"] == "finding")
            .map(|e| {
                assert_eq!(e["rule"], "program.layout_change", "{e}");
                e["byte_offset"].as_u64().unwrap_or_else(|| panic!("{e}"))
            })
            .collect();
        let text = String::from_utf8_lossy(&run(&[]).stdout).into_owned();
        assert_eq!(
            text.contains("program.layout_change"),
            !layouts.is_empty(),
            "{text}"
        );
        assert_eq!(
            text.contains("layout changes"),
            !layouts.is_empty(),
            "{text}"
        );
        (
            json["exit_code"].as_u64().unwrap(),
            json["first_problem"].as_str().map(str::to_owned),
            json["findings"].as_array().unwrap().len(),
            layouts,
        )
    };
    let want = alone(&dir, &seven_one(|_| true), &["--core-only"]);
    assert_eq!(want.0, 6);
    let (losing, gaining) = (seven_one(|g| g < 8), seven_one(|g| g >= 8));
    for policy in ["stop", "fixed", "split"] {
        for (stream, what) in [(&losing, "losing"), (&gaining, "gaining")] {
            let (got, code, text) = core(policy, stream);
            assert!(got == [want.clone()], "{policy}, {what}: {got:?}");
            assert_eq!(code, Some(0), "{policy}, {what}: {text}");
            assert_eq!(told(stream, policy), (0, None, 0, Vec::new()));
        }
    }

    let (five, three) = (fixture("eac3-50.ec3"), fixture("eac3-30.ec3"));
    let whole = fixture("eac3-71-tones.ec3");
    let cores = frames(&five).into_iter().chain(frames(&three));
    let dependents = frames(&whole).into_iter().skip(1).step_by(2);
    let changed: Vec<u8> = cores
        .zip(dependents)
        .flat_map(|(core, dependent)| [core, dependent].concat())
        .collect();
    // the programme keeps its seven channels
    let (json, code) = verify(&dir, &changed);
    assert_eq!(code, Some(0), "{json}");
    let [five, three] = [&five, &three].map(|s| alone(&dir, s, &[]));
    assert_eq!((five.0, three.0), (5, 3));
    let (got, code, text) = core("split", &changed);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!((got.len(), got[0] == five), (2, true));
    assert_eq!((got[1].0, got[1].2.len()), (3, three.2.len()));
    let (got, code, text) = core("stop", &changed);
    assert_eq!(code, Some(7), "{text}");
    assert!(got == [five.clone()], "{got:?}");
    assert!(
        text.contains("stopped at frame group 8"),
        "it says where: {text}"
    );
    let (got, code, _) = core("fixed", &changed);
    assert_eq!(
        (got.len(), got[0].2.len(), code),
        (1, 2 * five.2.len(), Some(7))
    );
    // the core alone is judged, and every report says the same of it
    let starts: Vec<u64> = frames(&changed)
        .iter()
        .scan(0, |at, f| Some(std::mem::replace(at, *at + f.len() as u64)))
        .step_by(2)
        .skip(8)
        .collect();
    let problem = "group 8: the core changed from [\"L\", \"C\", \"R\", \"Ls\", \"Rs\"] to \
                   [\"L\", \"C\", \"R\"]";
    for policy in ["stop", "fixed"] {
        let want = (7, Some(problem.to_string()), 1, starts.clone());
        assert_eq!(told(&changed, policy), want, "{policy}");
    }
    assert_eq!(told(&changed, "split"), (0, None, 0, Vec::new()));
    // the report names the programme the output began with
    let report = |stream: &[u8], policy: &str| {
        let input = dir.join("in.bin");
        std::fs::write(&input, stream).unwrap();
        let out = dir.join("told.wav");
        let args = [
            "--format",
            "wav",
            "--core-only",
            "--on-layout-change",
            policy,
        ];
        let ran = oadec(
            &[&["decode", path(&input)], &args[..], &["-o", path(&out)]].concat(),
            None,
        );
        String::from_utf8_lossy(&ran.stdout).into_owned()
    };
    assert!(report(&losing, "fixed").contains("8 (programme"));
    assert!(!report(&gaining, "fixed").contains("8 (programme"));

    // what a failed checksum is taken for is not the core's to change
    let struck = with_frames(&eac3(48_000), |i, frame| {
        if i == 3 {
            strike(frame);
        }
    });
    let [concealed, decoded] = ["conceal", "decode"].map(|policy| {
        let args = ["--on-crc-error", policy, "--core-only"];
        let [whole, core] = [&args[..2], &args].map(|a| parts(&dir, &struck, a, false).0);
        assert!(whole == core, "{policy}");
        core
    });
    assert!(concealed != decoded);
    std::fs::remove_dir_all(&dir).ok();
}

/// What the first frame says of its rate where its checksum fails. A decode
/// that conceals such a frame begins with the one after it. One that decodes
/// it (AC-3, or `--on-crc-error decode`) has begun an output of that rate,
/// and no other rate goes into it: the output ends behind the frame, whether
/// the stream changed there or the damage is all there is to it.
#[test]
fn a_damaged_first_frame_is_no_way_for_two_rates_into_one_file() {
    let dir = temp("first");
    let begins = |stream: &[u8]| {
        with_frames(stream, |i, frame| {
            if i == 0 {
                strike(frame);
            }
        })
    };
    let joined = |a: &[u8], b: &[u8]| [frames(a)[0], b].concat();
    let rest = |stream: &[u8]| stream[frames(stream)[0].len()..].to_vec();
    // a body that is no frame's, behind a header that is
    let trash = |stream: &[u8]| {
        with_frames(stream, |i, frame| {
            if i == 0 {
                for (k, byte) in frame.iter_mut().enumerate().skip(8) {
                    *byte = (37 * k + 11) as u8;
                }
            }
        })
    };
    let says_other = with_frames(&eac3(48_000), |i, frame| {
        if i == 0 {
            say_44100(frame);
        }
    });
    let decode = ["--on-crc-error", "decode"];
    for (what, args, stream, rates) in [
        (
            "AC-3",
            &[][..],
            joined(&begins(&ac3(48_000)), &ac3(32_000)),
            (48_000, 32_000),
        ),
        (
            "E-AC-3",
            &decode[..],
            joined(&begins(&eac3(48_000)), &eac3(32_000)),
            (48_000, 32_000),
        ),
        ("a damaged header", &decode, says_other, (44_100, 48_000)),
        (
            "a body lost",
            &[],
            joined(&trash(&ac3(48_000)), &ac3(32_000)),
            (48_000, 32_000),
        ),
    ] {
        let first = frames(&stream)[0].to_vec();
        let (one, _) = parts(&dir, &first, args, false);
        let two = alone(&dir, &rest(&stream), args);
        assert_eq!((one[0].1, two.1), rates, "{what}");
        for pipe in [false, true] {
            for more in [&[][..], &["--programme", "0"]] {
                let args = [args, more].concat();
                let (got, ran) = parts(&dir, &stream, &args, pipe);
                assert_eq!(ran.status.code(), Some(7), "{what}: {}", said(&ran));
                assert!(got == one, "{what}, pipe {pipe}: {got:?}");
                assert!(said(&ran).contains("stopped at frame group 1 "), "{what}");
                let split = [&args[..], &["--on-layout-change", "split"]].concat();
                let (got, _) = parts(&dir, &stream, &split, pipe);
                assert!(
                    got.len() == 2 && got[0] == one[0] && got[1] == two,
                    "{what}, pipe {pipe}: {got:?}"
                );
            }
        }
        let (json, _) = verify(&dir, &stream);
        assert_eq!(rate_changes(&json), Some((1, first.len() as u64)), "{what}");
    }

    // concealed, the frame is silence at the rate of the stream it is in
    let stream = joined(&begins(&eac3(48_000)), &eac3(32_000));
    let (got, ran) = parts(&dir, &stream, &[], false);
    assert!(!said(&ran).contains("sampling frequency"), "{}", said(&ran));
    let n = frames(&stream).len() * 1536 * 2 * 4;
    assert_eq!((got.len(), got[0].1, got[0].2.len()), (1, 32_000, n));

    // the objects, their render and the channels of a JOC programme
    let (stream, at) = joc("authored-scene.ec3", Some(1));
    let stream = begins(&stream);
    for args in OBJECTS {
        let args = [args, &decode].concat();
        let (want, ..) = objects(&dir, &stream[..at], &args, false);
        assert!(!want.is_empty());
        for pipe in [false, true] {
            let (got, code, text) = objects(&dir, &stream, &args, pipe);
            assert_eq!(code, Some(7), "{args:?}: {text}");
            assert!(got == want, "{args:?}, pipe {pipe}: {text}");
            assert!(text.contains("stopped at frame group 1:"), "{text}");
        }
    }
    let (got, _) = parts(&dir, &stream, &decode, false);
    assert!(got == parts(&dir, &stream[..at], &decode, false).0);
    std::fs::remove_dir_all(&dir).ok();
}

/// Where the change is: behind the first frame, before the last, together
/// with a change of the channels, and between the halved rates of E-AC-3
/// (`fscod2`), whose frames differ from the others in nothing else.
#[test]
fn a_part_begins_wherever_the_rate_changes() {
    let dir = temp("where");
    let (x, y) = (eac3(48_000), eac3(32_000));
    let last = frames(&y)[0].to_vec();
    let halved = |rate: u32| {
        with_frames(&eac3(rate), |_, frame| {
            // fscod goes to the place of numblkscod, six blocks both times
            assert_eq!(frame[4] >> 4 & 3, 3);
            frame[4] = 0xC0 | frame[4] >> 6 << 4 | frame[4] & 0x0F;
            fix_crcs(frame).unwrap();
        })
    };
    let [h48, h44, h32] = RATES.map(halved);
    let split = ["--on-layout-change", "split"];
    let both = "the channels of the programme and the sampling frequency";
    let rate = "the sampling frequency";
    let seven = seven_one(|_| true);
    for (what, a, b, args, says) in [
        (
            "behind the first",
            frames(&x)[0].to_vec(),
            y.clone(),
            &[][..],
            rate,
        ),
        ("before the last", x.clone(), last, &[], rate),
        ("7.1 to stereo", seven.clone(), y.clone(), &[], both),
        (
            "a 5.1 core to stereo",
            seven,
            y.clone(),
            &["--core-only"],
            both,
        ),
        ("48 to 24", x.clone(), h48.clone(), &[], rate),
        ("24 to 22.05", h48.clone(), h44, &[], rate),
        ("16 to 24", h32, h48, &[], rate),
    ] {
        let [one, two] = [&a, &b].map(|s| parts(&dir, s, args, false).0.remove(0));
        assert_ne!(one.1, two.1, "{what}");
        let stream = [&a[..], &b].concat();
        for pipe in [false, true] {
            let (got, _) = parts(&dir, &stream, args, pipe);
            assert!(got == [one.clone()], "{what}, pipe {pipe}: {got:?}");
            let report = dir.join("report.json");
            let args = [args, &split, &["--report", path(&report)]].concat();
            let (got, _) = parts(&dir, &stream, &args, pipe);
            assert!(
                got == [one.clone(), two.clone()],
                "{what}, pipe {pipe}: {got:?}"
            );
            let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
            let change = report["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["event"] == "config_change")
                .expect("the change");
            assert_eq!(change["what"], says, "{what}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// An object output counts nothing behind the change it ended at: neither the
/// bytes nor what is damaged there, which is of no sample it wrote. What is
/// damaged before it counts.
#[test]
fn an_object_output_answers_for_what_it_wrote() {
    let dir = temp("behind");
    let (stream, at) = joc("authored-scene.ec3", None);
    let junk: Vec<u8> = (0..100).collect();
    let input = dir.join("in.ec3");
    let report = |bytes: &[u8], policy: &str| {
        std::fs::write(&input, bytes).unwrap();
        let out = dir.join("o");
        let args = ["--format", "damf", "--on-crc-error", policy, "--json"];
        let args = [&["decode", path(&input)], &args[..], &["-o", path(&out)]].concat();
        let ran = oadec(&args, None);
        assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
        let json: Value = serde_json::from_slice(&ran.stdout).expect("JSON");
        let findings = json["findings"].as_array().unwrap().len();
        (json["bytes"].as_u64().unwrap(), findings, said(&ran))
    };
    let first = frames(&stream)[0].len();
    for policy in ["conceal", "decode"] {
        let behind = [&stream[..], &junk].concat();
        let (bytes, findings, text) = report(&behind, policy);
        assert_eq!((bytes, findings), (at as u64, 1), "{policy}: {text}");
    }
    let before = [&stream[..first], &junk, &stream[first..]].concat();
    let (bytes, findings, text) = report(&before, "decode");
    // the bytes are those up to the change, the skipped among them
    assert_eq!((bytes as usize, findings), (at + junk.len(), 3), "{text}");
    // the search for the next frame passes over the one right behind the junk
    let skipped = junk.len() + frames(&stream)[1].len();
    assert!(text.contains(&format!("{skipped} bytes skipped")), "{text}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The substreams of an access unit are held to independent substream 0,
/// whichever programme is verified and whatever its own rate does.
#[test]
fn another_programme_is_held_to_the_first_one_throughout() {
    let dir = temp("held");
    let first = eac3(48_000);
    let second = with_frames(&[first.clone(), eac3(32_000)].concat(), |_, frame| {
        frame[2] |= 1 << 3;
        fix_crcs(frame).unwrap();
    });
    let again = [first.clone(), first].concat();
    let both = frames(&again).into_iter().zip(frames(&second));
    let stream: Vec<u8> = both.flat_map(|(a, b)| [a, b].concat()).collect();
    let input = dir.join("in.ec3");
    std::fs::write(&input, &stream).unwrap();
    for programme in ["0", "1"] {
        let args = ["verify", "--json", "--programme", programme, path(&input)];
        let json: Value = serde_json::from_slice(&oadec(&args, None).stdout).expect("JSON");
        let rules = json["diagnostics"]["rules"].as_array().unwrap();
        let held = rules.iter().find(|r| r["id"] == "substream.alignment");
        assert_eq!(held.unwrap()["count"], 8, "programme {programme}");
    }
    // both change at once, and none is out of step with the other
    let first = [eac3(48_000), eac3(32_000)].concat();
    let both = frames(&first).into_iter().zip(frames(&second));
    let stream: Vec<u8> = both.flat_map(|(a, b)| [a, b].concat()).collect();
    let (json, _) = verify(&dir, &stream);
    let rules = json["diagnostics"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().all(|r| r["id"] != "substream.alignment"),
        "{json}"
    );
    std::fs::remove_dir_all(&dir).ok();
}
