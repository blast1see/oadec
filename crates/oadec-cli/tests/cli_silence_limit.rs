//! The silence a decode writes for damaged E-AC-3 frames has a limit: 4.002
//! seconds and 16 samples for each byte of them. What is left out is said,
//! and `info` and `verify` count every frame.
//!
//! The damaged frames are eight bytes, the header of a sound one that says
//! that this is all of it: 1536 samples that give 128.

#[path = "support/schema.rs"]
mod schema;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::{FrameHeader, frame::crc_ok};
use serde_json::Value;

const SCENE: &str = "tests/fixtures/authored-scene.ec3";
const FRAME: u64 = 1536;

fn frames(name: &str) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap();
    let mut rest = bytes.as_slice();
    let mut frames = Vec::new();
    while !rest.is_empty() {
        let (frame, after) = rest.split_at(FrameHeader::parse(rest).unwrap().frame_bytes);
        frames.push(frame.to_vec());
        rest = after;
    }
    frames
}

fn eight_bytes_of(frame: &[u8]) -> Vec<u8> {
    let mut short = frame[..6].to_vec();
    short[2] &= !7;
    short[3] = 3;
    short.extend([0, 0]);
    assert!(!crc_ok(&short, &FrameHeader::parse(&short).unwrap()));
    short
}

/// `before` sound frames, `damaged` of eight bytes and six sound ones.
fn stream(sound: &[Vec<u8>], before: usize, damaged: usize) -> Vec<u8> {
    let short = eight_bytes_of(&sound[0]).repeat(damaged);
    [
        sound[..before].concat(),
        short,
        sound[before..before + 6].concat(),
    ]
    .concat()
}

/// The damaged frames of `n` in a row at 48 kHz that are silence.
fn kept(n: u64) -> u64 {
    (192_096 + n * 8 * 16) / FRAME
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-silence-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], pipe: Option<&[u8]>, code: i32) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(if pipe.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = std::thread::scope(|scope| {
        if let Some(bytes) = pipe {
            let mut input = child.stdin.take().unwrap();
            scope.spawn(move || input.write_all(bytes));
        }
        child.wait_with_output().unwrap()
    });
    assert_eq!(out.status.code(), Some(code), "{args:?}: {}", said(&out));
    out
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The report of a decode, which is as its schema has it.
fn decoded(out: &Output) -> Value {
    let root = include_str!("../../../docs/schemas/decode-report.schema.json");
    let (root, report) = (serde_json::from_str(root).unwrap(), json(out));
    let mut errors = Vec::new();
    schema::validate(&root, &root, &report, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {report:#}");
    report
}

fn left_out(samples: u64) -> String {
    format!("{samples} samples of silence left out")
}

/// Holds a report to the samples left out, as a number and in its findings;
/// where there are none it speaks of none.
fn tells(report: &Value, samples: u64, what: &str) {
    let findings = report["findings"].as_array().unwrap().iter();
    let texts = findings.map(|f| f.as_str().unwrap());
    let told: Vec<&str> = texts.filter(|f| f.contains("left out")).collect();
    let field = &report["silence_left_out_samples"];
    if samples == 0 {
        assert!(told.is_empty() && field.is_null(), "{what}: {report:#}");
    } else {
        assert_eq!(told.len(), 1, "{what}: {told:?}");
        assert!(told[0].starts_with(&left_out(samples)), "{what}: {told:?}");
        assert_eq!(*field, samples, "{what}");
    }
}

/// A decode to samples, from a file, a pipe and one programme of all, leaves
/// the same out and says so; the ones that only read the stream do not.
#[test]
fn r21_p1_a_decode_leaves_silence_out_and_says_how_much() {
    let dir = temp("samples");
    let input = dir.join("in.ec3");
    let output = dir.join("out.pcm");
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    let sound = frames(SCENE);
    let damaged = 1000;
    let bytes = stream(&sound, 2, damaged);
    std::fs::write(&input, &bytes).unwrap();
    let gone = (damaged as u64 - kept(1000)) * FRAME;
    let groups = 8 + kept(1000);
    for extra in [&[][..], &["--core-only"], &["--on-layout-change", "split"]] {
        let tail = [&["--format", "pcm"], extra].concat();
        let args = [&["decode", from, "-o", to, "--json"], &tail[..]].concat();
        let report = decoded(&run(&args, None, 7));
        let file = std::fs::read(&output).unwrap();
        assert_eq!(file.len() as u64, groups * FRAME * 6 * 4, "{extra:?}");
        assert_eq!(report["samples"], groups * FRAME);
        assert_eq!(report["units"], groups);
        tells(&report, gone, &format!("{extra:?}"));
        assert_eq!(report["crc_concealed_syncframes"], damaged);
        assert_eq!(report["delivery"]["length"]["exact"], false);
        // the report for a reader comes by a call of its own
        let text = run(&[&["decode", from, "-o", to], &tail[..]].concat(), None, 7);
        assert!(std::fs::read(&output).unwrap() == file, "{extra:?}");
        assert!(said(&text).contains(&left_out(gone)), "{}", said(&text));
        if extra.contains(&"split") {
            continue; // which is files
        }
        let args = [&["decode", "-", "-o", "-"], &tail[..]].concat();
        let pipe = run(&args, Some(&bytes), 7);
        assert!(pipe.stdout == file, "{extra:?}: a pipe decodes as its file");
        assert!(said(&pipe).contains(&left_out(gone)), "{}", said(&pipe));
    }

    // a frame that is decoded all the same, and does not, counts its checksum
    // against the independent substream, in a group left out too
    let args = ["decode", from, "-o", to, "--format", "pcm", "--json"];
    let args = [&args[..], &["--on-crc-error", "decode"]].concat();
    let findings = json(&run(&args, None, 7))["findings"].to_string();
    for said in ["\"1000 CRC failures\"", &left_out(gone)] {
        assert!(findings.contains(said), "{findings}");
    }

    // 62 frames are 2 seconds, and nothing is left out
    let few = stream(&sound, 2, 62);
    std::fs::write(&output, &few).unwrap();
    let args = ["decode", "-", "-o", to, "--format", "pcm", "--json"];
    let report = decoded(&run(&args, Some(&few), 7));
    assert_eq!(report["samples"], 70 * FRAME);
    tells(&report, 0, "62 frames");

    for (command, code) in [("info", 0), ("verify", 7)] {
        let out = run(&[command, from, "--json"], None, code);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("left out"), "{command}");
        let samples = json(&out)["samples"].as_u64();
        assert_eq!(samples, Some(1008 * FRAME), "{command}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The core alone is what `--core-only` writes: a sound dependent substream
/// keeps no group of it, and keeps every one of the whole programme.
#[test]
fn r21_p1_the_core_alone_is_limited_by_itself() {
    let dir = temp("core");
    let sound = frames("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3");
    let mut bytes = sound[..6].concat();
    for _ in 0..200 {
        bytes.extend(eight_bytes_of(&sound[0]));
        bytes.extend(&sound[7]);
    }
    bytes.extend(sound[8..12].concat());
    let args = ["decode", "-", "-o", "-", "--format", "pcm"];
    let whole = run(&args, Some(&bytes), 7);
    assert_eq!(whole.stdout.len() as u64, 205 * FRAME * 8 * 4);
    assert!(!said(&whole).contains("left out"), "{}", said(&whole));
    let core = run(&[&args[..], &["--core-only"]].concat(), Some(&bytes), 7);
    let groups = 5 + kept(200);
    assert_eq!(core.stdout.len() as u64, groups * FRAME * 6 * 4);
    assert!(said(&core).contains(&left_out((205 - groups) * FRAME)));
    std::fs::remove_dir_all(dir).unwrap();
}

/// What is left of the 4.002 seconds goes on where the sampling frequency
/// changes: a stream does not get them again.
#[test]
fn r21_p1_a_change_of_rate_gives_no_second_allowance() {
    let dir = temp("rate");
    let fixture = |rate| frames(&format!("../oadec-eac3/tests/fixtures/eac3-20-{rate}.ec3"));
    let (slow, fast) = (fixture("32000"), fixture("48000"));
    let bytes = [stream(&slow, 2, 200), stream(&fast, 2, 200)].concat();
    let input = dir.join("in.ec3");
    std::fs::write(&input, &bytes).unwrap();
    let output = dir.join("out.pcm");
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    let args = ["decode", from, "-o", to, "--format", "pcm", "--json"];
    let args = [&args[..], &["--on-layout-change", "split"]].concat();
    let report = decoded(&run(&args, None, 7));
    // 4.002 seconds are 128064 samples at 32 kHz; what is left of them there
    // is less than a frame, and the bytes pay for the rest, but for the first
    // of the frames at 48 kHz: it has the end of the sound before it
    let first = (128_064 + 200 * 128) / FRAME;
    let left = (128_064 + 200 * 128) % FRAME;
    let second = (left * 48 / 32 + 200 * 128) / FRAME + 1;
    assert_eq!(
        report["samples"],
        (16 + first + second) * FRAME,
        "{report:#}"
    );
    tells(&report, (400 - first - second) * FRAME, "both rates");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The output begins with the first group, at its rate, though it is silence
/// that has no room: the sound after it is written at its own rate, and no
/// output is empty.
#[test]
fn r21_p1_the_output_opens_with_the_first_group() {
    let dir = temp("opens");
    let fixture = |rate| frames(&format!("../oadec-eac3/tests/fixtures/eac3-20-{rate}.ec3"));
    let rate_of = |wave: &Value| {
        let bytes = std::fs::read(wave.as_str().unwrap()).unwrap();
        let format = bytes.windows(4).position(|name| name == b"fmt ").unwrap();
        u32::from_le_bytes(bytes[format + 12..][..4].try_into().unwrap())
    };
    let (slow, fast) = (fixture("32000"), fixture("48000"));
    let holds = |frame: &[u8]| {
        let mut short = eight_bytes_of(frame);
        oadec_eac3::repair::fix_crcs(&mut short).unwrap();
        short
    };
    let input = dir.join("in.ec3");
    let output = dir.join("out.wav");
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    let opened = |bytes: &[&[u8]], policy: &str| {
        std::fs::write(&input, bytes.concat()).unwrap();
        let args = ["decode", from, "-o", to, "--format", "wav", "--json"];
        let args = [&args[..], &["--on-layout-change", policy]].concat();
        let report = decoded(&run(&args, None, 7));
        let parts = report["parts"].as_array().unwrap().iter();
        let rates: Vec<u32> = parts.map(rate_of).collect();
        (rates, report)
    };
    let sound = [&slow[0][..], &slow[1]].concat();
    // damaged frames of one rate, then one that opens the output
    let start = |of: &[u8], n| [eight_bytes_of(of).repeat(n), holds(of)].concat();

    // the damaged frames that say another rate are no change of it
    let others = holds(&fast[0]).repeat(11);
    for policy in ["stop", "split"] {
        let (rates, report) = opened(&[&start(&slow[0], 125), &others, &sound], policy);
        let silent = 128_064 + 125 * 128 + FRAME;
        assert_eq!(rates, [32_000], "{policy}");
        assert_eq!(report["samples"], silent + 2 * FRAME, "{policy}");
    }

    // a sound frame of another rate is one, and what was before it is there
    let start = start(&fast[0], 300);
    let silent = 192_096 + 300 * 128 + FRAME;
    let (rates, report) = opened(&[&start, &sound], "stop");
    assert_eq!(rates, [48_000]);
    assert_eq!(report["samples"], silent);
    let (rates, report) = opened(&[&start, &sound], "split");
    assert_eq!(rates, [48_000, 32_000]);
    assert_eq!(report["samples"], silent + 2 * FRAME);

    // also where the frame that says so is left out, and a damaged one that
    // says yet another is the first that has room
    let mut change = slow[0][..40].to_vec();
    (change[2], change[3]) = (change[2] & !7, 19);
    change[6..].fill(0xFF);
    oadec_eac3::repair::fix_crcs(&mut change).unwrap();
    let others = holds(&fixture("44100")[0]).repeat(12);
    let (rates, report) = opened(&[&start, &change, &others, &sound], "split");
    assert_eq!(rates, [48_000, 32_000]);
    let second = 1 + 2;
    assert_eq!(report["samples"], silent + second * FRAME);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The frames of the groups left out are damaged as those of the others are:
/// a decode finds in them what `verify` does, each in its own substream.
#[test]
fn r21_p1_the_groups_left_out_are_counted_as_verify_counts_them() {
    let dir = temp("counted");
    let sound = frames("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3");
    let short: Vec<Vec<u8>> = sound[..2].iter().map(|f| eight_bytes_of(f)).collect();
    let bytes = [
        sound[..8].concat(),
        short.concat().repeat(200),
        sound[8..16].concat(),
    ];
    let input = dir.join("in.ec3");
    let output = dir.join("out.pcm");
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    std::fs::write(&input, bytes.concat()).unwrap();
    let told = |report: &Value| -> Vec<String> {
        let findings = report["findings"].as_array().unwrap().iter();
        let texts = findings.map(|f| f.as_str().unwrap().to_string());
        texts.filter(|f| f.contains("CRC failures")).collect()
    };
    let verify = json(&run(&["verify", from, "--json"], None, 7));
    let want = [
        "200 CRC failures",
        "200 CRC failures in dependent substream 0",
    ];
    let failures = &verify["failures"];
    assert_eq!(failures["crc_failures"], 200);
    assert_eq!(failures["substream_crc_failures"], 200);
    let args = ["decode", from, "-o", to, "--format", "pcm", "--json"];
    let report = decoded(&run(&args, None, 7));
    assert!(report["silence_left_out_samples"].is_u64(), "{report:#}");
    assert_eq!(told(&report)[..2], want);
    // the objects are not told apart
    let input = dir.join("objects.ec3");
    let from = input.to_str().unwrap();
    let base = dir.join("out");
    std::fs::write(&input, stream(&frames(SCENE), 2, 300)).unwrap();
    let args = ["decode", from, "--json", "--format", "damf", "-o"];
    let args = [&args[..], &[base.to_str().unwrap()]].concat();
    let report = decoded(&run(&args, None, 7));
    assert_eq!(told(&report), ["300 CRC failures"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Each programme has an allowance of its own, the one it has where it is
/// decoded alone.
#[test]
fn r21_p1_each_programme_has_its_own_allowance() {
    let dir = temp("all");
    let sound = frames(SCENE);
    let other: Vec<Vec<u8>> = frames("../oadec-eac3/tests/fixtures/eac3-20-48000.ec3")
        .into_iter()
        .map(|mut frame| {
            frame[2] = frame[2] & !0x38 | 1 << 3;
            oadec_eac3::repair::fix_crcs(&mut frame).unwrap();
            frame
        })
        .collect();
    let (short, second) = (eight_bytes_of(&sound[0]), eight_bytes_of(&other[0]));
    let mut bytes = Vec::new();
    for n in 0..306 {
        if (3..303).contains(&n) {
            bytes.extend(short.iter().chain(&second));
        } else {
            let n = if n < 3 { n } else { n - 300 };
            bytes.extend(sound[n].iter().chain(&other[n]));
        }
    }
    let input = dir.join("in.ec3");
    std::fs::write(&input, &bytes).unwrap();
    let output = dir.join("out.pcm");
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    let args = ["decode", from, "--format", "pcm", "--json", "-o", to];
    let all = [&args[..], &["--programme", "all"]].concat();
    let every = decoded(&run(&all, None, 7));
    for (id, channels) in [(0, 6), (1, 2)] {
        let report = &every["programmes"][id];
        tells(report, (300 - kept(300)) * FRAME, &format!("{id}"));
        let all = std::fs::read(report["parts"][0].as_str().unwrap()).unwrap();
        assert_eq!(all.len() as u64, (6 + kept(300)) * FRAME * channels * 4);
        run(
            &[&args[..], &["--programme", &id.to_string()]].concat(),
            None,
            7,
        );
        assert!(std::fs::read(&output).unwrap() == all, "programme {id}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The objects are as long as the samples. 1023 frames are one turn of the
/// JOC sequence counter, so it follows on behind them if every one is
/// counted: what is left out is no gap, and nothing for `--fill-missing`.
#[test]
fn r21_p1_the_objects_leave_the_same_out_and_see_no_gap() {
    let dir = temp("objects");
    let sound = frames(SCENE);
    let base = dir.join("out");
    for before in [2, 0] {
        let bytes = stream(&sound, before, 1023);
        // at the beginning it is samples that are counted, not frames
        let silent = match before {
            0 => 192_096 + 1023 * 128,
            _ => kept(1023) * FRAME,
        };
        let samples = (before as u64 + 6) * FRAME + silent;
        let gone = 1023 * FRAME - silent;
        let mut metadata = Vec::new();
        for extra in [
            &["--format", "damf"][..],
            &["--format", "damf", "--fill-missing"],
            &["--format", "damf", "--metadata-only"],
            &["--format", "adm"],
            &["--render", "5.1"],
        ] {
            let args = ["decode", "-", "--json", "-o", base.to_str().unwrap()];
            let out = run(&[&args[..], extra].concat(), Some(&bytes), 7);
            let report = decoded(&out);
            let what = format!("{before} {extra:?}: {}", said(&out));
            assert_eq!(report["samples"], samples - 256, "{what}");
            tells(&report, gone, &what);
            assert_eq!(report["delivery"]["length"]["missing_count"], 0, "{what}");
            assert_eq!(report["crc_concealed_syncframes"], 1023, "{what}");
            // at the beginning they are in no group
            assert!(said(&out).contains("1023 CRC failures"), "{what}");
            assert!(
                !said(&out).contains("did not follow the previous one"),
                "{what}"
            );
            if extra.contains(&"damf") {
                metadata.push(std::fs::read(base.with_extension("atmos.metadata")).unwrap());
            }
        }
        assert!(metadata[0] == metadata[1] && metadata[0] == metadata[2]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A decode of the metadata alone makes no samples before the first damage,
/// and has the time line of the one that makes them all: a group that stays
/// for the end of a sound stays there, and behind silence none does.
#[test]
fn r21_p1_the_metadata_alone_leaves_out_what_the_samples_do() {
    let dir = temp("metadata-alone");
    let sound = frames(SCENE);
    let base = dir.join("out");
    let short = eight_bytes_of(&sound[0]);
    let mut bytes = stream(&sound, 2, 300);
    for _ in 0..3 {
        // the first is the end of the sound before
        bytes.extend(short.repeat(4));
        bytes.extend(sound[2..4].concat());
    }
    // more than is held of a pipe, which can be read once behind that
    bytes.extend(sound.concat());
    assert!(bytes.len() > 64 << 10);
    // damaged frames of no known programme: silence before the next group,
    // which has the end of the first sound in it
    let mut unknown = short.clone();
    unknown[2] |= 1 << 3;
    let mut holds = short.clone();
    oadec_eac3::repair::fix_crcs(&mut holds).unwrap();
    let apart = [
        &sound[0][..],
        &unknown,
        &short.repeat(200),
        &holds,
        &sound[1..5].concat(),
    ];
    let named = dir.join("in.ec3");
    let streams = [bytes, apart.concat()];
    for (bytes, input) in (streams.iter()).flat_map(|b| [(b, named.to_str().unwrap()), (b, "-")]) {
        std::fs::write(&named, bytes).unwrap();
        let mut metadata = Vec::new();
        for extra in [&[][..], &["--metadata-only"]] {
            let args = ["decode", input, "--json", "--format", "damf"];
            let args = [&args[..], &["-o", base.to_str().unwrap()], extra].concat();
            let out = run(&args, (input == "-").then_some(bytes), 7);
            let report = decoded(&out);
            metadata.push((
                report["silence_left_out_samples"].clone(),
                report["samples"].clone(),
                report["crc_concealed_syncframes"].clone(),
                (report["bytes"].clone(), report["units"].clone()),
                report["findings"].clone(),
                std::fs::read(base.with_extension("atmos.metadata")).unwrap(),
            ));
        }
        assert!(metadata[0].0.as_u64().is_some_and(|left| left > 0));
        assert_eq!(metadata[0].0, metadata[1].0, "{input}");
        assert!(metadata[0] == metadata[1], "{input}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A frame with enhanced coupling waits for the one after it. The one that
/// waits where the first damaged frame comes is from before the damage, and
/// has no samples; the damaged one and all after it have them. Each comes out,
/// and is counted by the decorrelation, as where all of them have samples.
#[test]
fn r21_p1_a_frame_that_waits_for_the_damage_has_no_samples() {
    use oadec_eac3::{Decorrelation, Options, ProgramConfig, ProgramDecoder, SilenceAllowance};
    let dir = temp("waits");
    let coupled = dir.join("coupled.ec3");
    let to = coupled.to_str().unwrap();
    run(&["eac3-ecpl-inject", SCENE, "-o", to], None, 0);
    let sound = frames(to);
    std::fs::remove_dir_all(dir).unwrap();
    let short = eight_bytes_of(&sound[0]);
    let mut all = sound[..2].to_vec();
    all.extend(std::iter::repeat_n(short.clone(), 200));
    all.extend([&sound[2..4], &[short], &sound[4..6]].concat());
    let decoded = |samples| {
        let options = Options {
            ecpl_full: true,
            samples,
            ..Options::default()
        };
        let limit = Some(SilenceAllowance::new(false));
        let config = ProgramConfig {
            decorrelation: Decorrelation::Experimental,
            ..ProgramConfig::default()
        };
        let mut decoder =
            ProgramDecoder::with_config(options, config).with_silence_allowance(limit);
        let (mut places, mut has) = (Vec::new(), Vec::new());
        for call in 0..=all.len() {
            if let Some(frame) = all.get(call) {
                let header = FrameHeader::parse(frame).unwrap();
                decoder.push(frame, &header).unwrap();
            } else {
                decoder.finish().unwrap();
            }
            while let Some(g) = decoder.pop() {
                places.push((call, g.index, g.silence_left_out));
                has.push(g.core().pcm.iter().all(|channel| !channel.is_empty()));
            }
        }
        let counted = decoder.decorrelation().iter();
        (
            (places, counted.map(|(_, frames)| frames).sum::<u64>()),
            has,
        )
    };
    let (want, _) = decoded(true);
    let (got, has) = decoded(false);
    assert!(want.0.iter().any(|(.., left_out)| *left_out > 0));
    assert_eq!(want.1, all.len() as u64);
    assert_eq!(got, want);
    let from = has.iter().position(|&has| has);
    assert_eq!(from, Some(2));
    assert!(has[2..].iter().all(|&has| has));
}
