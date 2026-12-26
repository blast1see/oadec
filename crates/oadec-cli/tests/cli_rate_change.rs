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

/// The JOC fixture, and the byte from which its frames say 44.1 kHz.
fn joc() -> (Vec<u8>, usize) {
    let whole = fixture("authored-scene.ec3");
    let all = frames(&whole);
    let independent =
        |f: &[u8]| FrameHeader::parse(f).unwrap().stream_type != StreamType::Dependent;
    let half = all.iter().filter(|f| independent(f)).count() / 2;
    let from = (0..all.len())
        .filter(|&i| independent(all[i]))
        .nth(half)
        .unwrap();
    let at = all[..from].iter().map(|f| f.len()).sum();
    let stream = with_frames(&whole, |i, frame| {
        if i >= from {
            say_44100(frame);
            fix_crcs(frame).unwrap();
        }
    });
    (stream, at)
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

/// The parts a decode of `stream` with `args` writes, and the run.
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
    let mut waves = Vec::new();
    for n in 1.. {
        let file = if n == 1 {
            out.clone()
        } else {
            dir.join(format!("out.{n:03}.wav"))
        };
        if !file.exists() {
            break;
        }
        waves.push(wave(&file));
        std::fs::remove_file(file).unwrap();
    }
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
                    assert_eq!(ran.status.code(), Some(7), "{what}: {}", said(&ran));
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
    assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
    let (at_48, at_32) = (alone(&dir, &x, &[]), alone(&dir, &y, &[]));
    assert!(got[0] == at_48 && got[1] == at_32 && got[2] == at_48 && got.len() == 3);
    let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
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
                *frame.last_mut().unwrap() ^= 1;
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

/// An object output ends at the change with what the frames before it alone
/// give, byte for byte, and the summary's duration is that of what was
/// written; a damaged frame that says another rate ends nothing.
#[test]
fn an_object_output_ends_where_the_sampling_frequency_changes() {
    let dir = temp("objects");
    let (stream, at) = joc();
    let input = dir.join("in.ec3");
    let run = |bytes: &[u8], args: &[&str], pipe: bool| {
        let to = dir.join("to");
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
        (files(&to), ran.status.code(), text)
    };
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
    for args in [
        &["--format", "damf"][..],
        &["--format", "adm"],
        &["--render", "5.1"],
    ] {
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
    let want = alone(&dir, &seven_one(|_| true), &["--core-only"]);
    assert_eq!(want.0, 6);
    let (losing, gaining) = (seven_one(|g| g < 8), seven_one(|g| g >= 8));
    for policy in ["stop", "fixed", "split"] {
        for (stream, what) in [(&losing, "losing"), (&gaining, "gaining")] {
            let (got, code, text) = core(policy, stream);
            assert!(got == [want.clone()], "{policy}, {what}: {got:?}");
            assert!(!text.contains("layout change"), "{policy}, {what}: {text}");
            // a decode that keeps the channels waits for the dependent that
            // left, and says that it did
            let waited = text.contains("flushed after they stopped supplying frames");
            assert_eq!(waited, what == "losing" && policy != "split", "{text}");
            assert_eq!(code, Some(if waited { 7 } else { 0 }), "{policy}: {text}");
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
    std::fs::remove_dir_all(&dir).ok();
}
