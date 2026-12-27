//! `--drop-decoder-delay`: a decode of an AC-3 family stream to samples
//! without the 256 samples of the decoder's delay. What is written is what is
//! written without the option, less the first 256 samples of the output and of
//! every part the decoder begins anew at, and nothing else changes but the
//! reports of the length.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use oadec_eac3::repair::fix_crcs;
use serde_json::{Value, json};

#[path = "support/programmes.rs"]
mod programmes;
#[path = "support/schema.rs"]
mod schema;

const DROP: &str = "--drop-decoder-delay";
const DELAY: usize = 256;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("oadec-delay-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn at(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn input(&self, bytes: &[u8]) -> String {
        let input = self.at("input.bin");
        fs::write(&input, bytes).unwrap();
        input
    }

    /// The files whose names begin with `stem`, by the rest of their names.
    fn files(&self, stem: &str) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?;
                let rest = name.strip_prefix(stem)?.to_owned();
                Some((rest, fs::read(&path).unwrap()))
            })
            .collect();
        files.sort();
        files
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(args: &[&str], stdin: Option<&[u8]>) -> Output {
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
        .unwrap();
    std::thread::scope(|scope| {
        if let Some(bytes) = stdin {
            let mut input = child.stdin.take().unwrap();
            // a run that refuses its options reads nothing
            scope.spawn(move || drop(input.write_all(bytes)));
        }
        child.wait_with_output().unwrap()
    })
}

fn said(ran: &Output) -> String {
    String::from_utf8_lossy(&ran.stderr).replace("\r\n", "\n")
}

fn fixture(name: &str) -> Vec<u8> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::read(root.join("tests/fixtures").join(name))
        .or_else(|_| fs::read(root.join("../oadec-eac3/tests/fixtures").join(name)))
        .unwrap()
}

fn ac3(name: &str) -> Vec<u8> {
    let recipe = oadec_synth::ac3_recipe::find_ac3(name).expect("the recipe");
    recipe.stream().expect("the recipe writes its stream").bytes
}

/// The `delivery.length` of a report, the report held to its schema.
fn length(report: &[u8]) -> Value {
    let value: Value = serde_json::from_slice(report).expect("a report");
    let root = include_str!("../../../docs/schemas/decode-report.schema.json");
    let root: Value = serde_json::from_str(root).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, &value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {value}");
    value["delivery"]["length"].clone()
}

/// The decode of `stream` to headerless samples with `args`.
fn pcm(stream: &[u8], args: &[&str]) -> (Vec<u8>, Option<i32>) {
    let line = ["decode", "-", "--format", "pcm", "-o", "-"];
    let ran = run(&[&line[..], args].concat(), Some(stream));
    (ran.stdout, ran.status.code())
}

/// Every codec, rate and number of channels loses the same 256 samples, in
/// every container and sample format, from a file and from a pipe, to one file,
/// a file of each channel and standard output.
#[test]
fn r19_p8_every_output_loses_its_first_256_samples_and_no_other() {
    let streams = [
        ("ac3 48", ac3("ac3-plain"), 2),
        ("ac3 44.1", ac3("ac3-delta-44100"), 2),
        ("ac3 32", ac3("ac3-delta-32000"), 2),
        ("eac3 48", fixture("eac3-20-48000.ec3"), 2),
        ("eac3 44.1", fixture("eac3-20-44100.ec3"), 2),
        ("eac3 32", fixture("eac3-20-32000.ec3"), 2),
        ("eac3 7.1", fixture("eac3-71-tones.ec3"), 8),
    ];
    // side by side, a thread for each stream
    std::thread::scope(|scope| {
        for (what, stream, channels) in &streams {
            scope.spawn(|| loses_its_first_256(what, stream, *channels));
        }
    });
}

fn loses_its_first_256(what: &str, stream: &[u8], channels: usize) {
    let (whole, code) = pcm(stream, &[]);
    assert_eq!(code, Some(0), "{what}");
    let kept = &whole[DELAY * channels * 4..];
    let (got, code) = pcm(stream, &[DROP]);
    assert_eq!(code, Some(0), "{what}");
    assert!(got == kept, "{what}: to standard output");
    for args in [
        &["--format", "pcm"][..],
        &["--format", "wav"],
        &["--format", "caf"],
        &["--format", "w64"],
        &["--format", "pcm", "--sample-format", "s24"],
        &["--format", "wav", "--sample-format", "s32"],
        &["--format", "pcm", "--split-mono"],
        &["--format", "pcm", "--core-only"],
        &["--format", "pcm", "--on-layout-change", "stop"],
    ] {
        for from in ["file", "report", "pipe"] {
            let dir = Dir::new();
            let input = dir.input(stream);
            let decode = |stem: &str, more: &[&str]| {
                let from_pipe = from == "pipe";
                let input = if from_pipe { "-" } else { &input };
                let out = dir.at(&format!("{stem}.x"));
                let json = if from == "report" {
                    &["--json"][..]
                } else {
                    &[]
                };
                let line = ["decode", input, "-o", &out];
                let ran = run(
                    &[&line[..], args, json, more].concat(),
                    from_pipe.then_some(stream),
                );
                assert_eq!(
                    ran.status.code(),
                    Some(0),
                    "{what} {args:?}: {}",
                    said(&ran)
                );
                let told = "decoder delay: 256 samples left out of the output\n";
                let tells = !more.is_empty() && json.is_empty();
                assert_eq!(said(&ran).contains(told), tells, "{}", said(&ran));
                (dir.files(stem), ran.stdout)
            };
            let ((on, report), (off, before)) = (decode("on", &[DROP]), decode("off", &[]));
            assert_eq!(on.len(), off.len(), "{what} {args:?}");
            assert!(!on.is_empty());
            // the bytes 256 samples take in each file
            let files = on.len();
            let wide = if args.contains(&"s24") { 3 } else { 4 };
            let wide = if args.contains(&"--core-only") && channels == 8 {
                6 * wide
            } else {
                channels / files * wide
            };
            for ((name, on), (_, off)) in on.iter().zip(&off) {
                let what = format!("{what} {args:?} {from} {name}");
                assert_eq!(on.len() + DELAY * wide, off.len(), "{what}");
                let samples = off.len() / wide * wide;
                let header = off.len() - samples.min(whole.len() / channels / 4 * wide);
                assert!(on[header..] == off[header + DELAY * wide..], "{what}");
            }
            if from == "report" {
                let (on, off) = (length(&report), length(&before));
                assert_eq!(on["dropped_delay_samples"], DELAY);
                assert!(off.get("dropped_delay_samples").is_none(), "{off}");
                let samples = |l: &Value| l["samples"].as_u64().unwrap();
                assert_eq!(samples(&on) + DELAY as u64, samples(&off));
                assert_eq!(on["exact"], true);
            }
        }
    }
}

/// Silence in the place of lost frames at the beginning is part of the output:
/// its first 256 samples go, and what follows is where it was. Of 66 lost
/// frames the decoder keeps the count of the samples alone.
#[test]
fn r19_p8_the_samples_go_from_silence_too() {
    for lost in [2, 66] {
        loses_its_first_256_of_silence(lost);
    }
}

fn loses_its_first_256_of_silence(lost: usize) {
    let groups = programmes::groups(&fixture("eac3-20-48000.ec3").repeat(9));
    let stream = programmes::joined(&programmes::damaged(&groups, 0..lost));
    let ((whole, a), (got, b)) = (pcm(&stream, &[]), pcm(&stream, &[DROP]));
    assert_eq!((a, b), (Some(7), Some(7)));
    assert!(whole[..DELAY * 8].iter().all(|&byte| byte == 0));
    assert!(got == whole[DELAY * 8..], "from a pipe");
    let dir = Dir::new();
    let (input, out) = (dir.input(&stream), dir.at("o.pcm"));
    let ran = run(
        &["decode", &input, "--format", "pcm", DROP, "-o", &out],
        None,
    );
    assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
    assert!(fs::read(&out).unwrap() == got, "from a file");
}

/// Channels, rate, samples and time reference of a WAVE file of floats.
fn wave(bytes: &[u8]) -> (u16, u32, Vec<u8>, u64) {
    let (mut at, mut fmt, mut first) = (12, None, 0);
    loop {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..at + 8 + size];
        match &bytes[at..at + 4] {
            b"fmt " => fmt = Some(body),
            b"bext" => first = u64::from_le_bytes(body[338..346].try_into().unwrap()),
            b"data" => {
                let fmt = fmt.expect("a fmt chunk");
                return (
                    u16::from_le_bytes([fmt[2], fmt[3]]),
                    u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
                    body.to_vec(),
                    first,
                );
            }
            _ => {}
        }
        at += 8 + size + size % 2;
    }
}

/// Under `--on-layout-change split` a part loses its first 256 samples where
/// the decoder begins anew: at another sampling frequency, and at other
/// channels of the core. Such a part is what its frames alone decode to with
/// the option. A dependent substream that comes or goes leaves the decoder of
/// the core as it was, and no sample is lost there. A part that begins anew has
/// the time reference it has without the option; one that goes on has the
/// sound 256 samples earlier than without it, and its reference says so.
#[test]
fn r19_p8_a_part_loses_the_delay_where_the_decoder_begins_anew() {
    let (two, slow) = (fixture("eac3-20-48000.ec3"), fixture("eac3-20-44100.ec3"));
    let (five, wide) = (fixture("eac3-50.ec3"), fixture("eac3-71-tones.ec3"));
    let groups = programmes::groups(&wide);
    let cores = programmes::joined(&programmes::without_dependents(&groups, 10..20));
    for (what, stream, alone, anew) in [
        (
            "rate",
            [&two[..], &slow, &two].concat(),
            vec![&two, &slow, &two],
            [true; 3],
        ),
        (
            "core",
            [&two[..], &five, &two].concat(),
            vec![&two, &five, &two],
            [true; 3],
        ),
        ("dependents", cores, vec![], [true, false, false]),
    ] {
        let dir = Dir::new();
        let input = dir.input(&stream);
        let decode = |stem: &str, more: &[&str]| {
            let out = dir.at(&format!("{stem}.wav"));
            let line = [
                "decode",
                &input,
                "--on-layout-change",
                "split",
                "--bext",
                "--json",
            ];
            let ran = run(&[&line[..], &["-o", &out], more].concat(), None);
            assert_eq!(ran.status.code(), Some(0), "{what}: {}", said(&ran));
            let parts: Vec<_> = dir.files(stem);
            // `on.wav` sorts behind `on.002.wav`
            let mut parts: Vec<_> = parts.iter().map(|(_, bytes)| wave(bytes)).collect();
            parts.rotate_right(1);
            (parts, length(&ran.stdout))
        };
        let ((on, told), (off, _)) = (decode("on", &[DROP]), decode("off", &[]));
        assert_eq!((on.len(), off.len()), (3, 3), "{what}");
        for (k, (on, off)) in on.iter().zip(&off).enumerate() {
            let cut = if anew[k] {
                DELAY * usize::from(off.0) * 4
            } else {
                0
            };
            assert!(on.2 == off.2[cut..], "{what}: part {k}");
            assert_eq!((on.0, on.1), (off.0, off.1), "{what}: part {k}");
            let first = if anew[k] { off.3 } else { off.3 - DELAY as u64 };
            assert_eq!(on.3, first, "{what}: the time reference of part {k}");
            if let Some(alone) = alone.get(k) {
                assert!(on.2 == pcm(alone, &[DROP]).0, "{what}: part {k} alone");
            }
        }
        let dropped = DELAY * anew.iter().filter(|&&a| a).count();
        assert_eq!(told["dropped_delay_samples"], dropped, "{what}");
        let written: usize = on.iter().map(|p| p.2.len() / 4 / usize::from(p.0)).sum();
        assert_eq!(told["samples"], written, "{what}");
        // where the output ends at the change, what is said of its length is
        // the length it has
        if what == "rate" {
            let out = dir.at("stopped.wav");
            let to_file = run(&["decode", &input, "-o", &out, DROP], None);
            let line = ["decode", "-", "--format", "pcm", "-o", "-", DROP];
            let to_pipe = run(&line, Some(&stream));
            assert_eq!(to_pipe.stdout.len(), (8 * 1536 - DELAY) * 8);
            for ran in [to_file, to_pipe] {
                assert_eq!(ran.status.code(), Some(7), "{}", said(&ran));
                assert!(
                    said(&ran).contains("; 12032 samples written"),
                    "{}",
                    said(&ran)
                );
            }
        }
        // one file that keeps its channels has one beginning
        if what != "rate" {
            let ((on, _), (off, _)) = (
                pcm(&stream, &[DROP, "--on-layout-change", "fixed"]),
                pcm(&stream, &["--on-layout-change", "fixed"]),
            );
            assert!(
                on == off[DELAY * usize::from(wave_channels(what)) * 4..],
                "{what}"
            );
        }
    }
}

fn wave_channels(what: &str) -> u16 {
    if what == "core" { 2 } else { 8 }
}

/// A core whose channels change inside a programme that keeps all of its own
/// begins no part, and none is lost where a later one begins around the new
/// core.
#[test]
fn r19_p8_a_core_that_changed_before_the_part_costs_nothing() {
    let core = |name: &str| programmes::groups(&fixture(name));
    let wide = programmes::groups(&fixture("eac3-71-tones.ec3"));
    // 5.0, then 3.0, with the same dependent, which then goes
    let mut stream = Vec::new();
    for (k, group) in core("eac3-50.ec3")
        .iter()
        .take(4)
        .chain(core("eac3-30.ec3").iter().take(8))
        .enumerate()
    {
        stream.extend_from_slice(&group[0]);
        if k < 8 {
            stream.extend_from_slice(&wide[k][1]);
        }
    }
    let dir = Dir::new();
    let input = dir.input(&stream);
    let line = ["decode", &input, "--on-layout-change", "split", "--json"];
    let ran = run(
        &[&line[..], &["-o", &dir.at("on.wav"), DROP]].concat(),
        None,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    assert_eq!(dir.files("on").len(), 2);
    assert_eq!(length(&ran.stdout)["dropped_delay_samples"], DELAY);
}

/// Each programme of a stream loses its own 256 samples and says so; the run
/// says it of the programme whose length it gives.
#[test]
fn r19_p8_every_programme_loses_its_own() {
    let short = programmes::programme("eac3-20-coupled.ec3", 0);
    let long = programmes::programme("eac3-71-tones.ec3", 1);
    let lanes = [short, long].map(programmes::Lane::from_start);
    let stream = programmes::interleaved(&lanes);
    let dir = Dir::new();
    let input = dir.input(&stream);
    let line = ["decode", &input, "--format", "pcm", "--programme", "all"];
    let log = dir.at("log.jsonl");
    let on = ["-o", &dir.at("on.x"), "--json", "--events", &log, DROP];
    let ran = run(&[&line[..], &on].concat(), None);
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    assert_eq!(length(&ran.stdout)["dropped_delay_samples"], DELAY);
    let report: Value = serde_json::from_slice(&ran.stdout).unwrap();
    for member in report["programmes"].as_array().unwrap() {
        let length = &member["delivery"]["length"];
        assert_eq!(length["dropped_delay_samples"], DELAY, "{member}");
    }
    let log = fs::read_to_string(&log).unwrap();
    let finish: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(finish["delivery"], report["delivery"]);
    let events = include_str!("../../../docs/schemas/events.schema.json");
    let events: Value = serde_json::from_str(events).unwrap();
    let mut errors = Vec::new();
    schema::validate(&events, &events, &finish, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {finish}");
    let off = ["-o", &dir.at("off.x")];
    let ran = run(&[&line[..], &off].concat(), None);
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    let (on, off) = (dir.files("on"), dir.files("off"));
    assert_eq!((on.len(), off.len()), (2, 2));
    for ((on, off), channels) in on.iter().zip(&off).zip([2, 8]) {
        assert_eq!(on.0, off.0);
        assert!(on.1 == off.1[DELAY * channels * 4..], "{}", on.0);
    }
}

/// A frame of mono E-AC-3 of one block, 256 samples: its coefficients have no
/// bits, and what it decodes to is the dither in their place.
fn one_block() -> Vec<u8> {
    one_block_of(0, 0, 62)
}

/// Such a frame that is whole and does not decode: its exponents fall below
/// nought.
fn unreadable() -> Vec<u8> {
    one_block_of(0, 0, 0)
}

/// Such a frame of the stream type `strmtyp`, the rate `fscod` and the exponents
/// `differences`, three to a group.
fn one_block_of(strmtyp: u64, fscod: u64, differences: u64) -> Vec<u8> {
    const BYTES: usize = 64;
    let mut w = oadec_synth::bits::BitWriter::new();
    for (bits, value) in [
        // syncword; strmtyp, substreamid, frmsiz, fscod, numblkscod, acmod,
        // lfeon, bsid, dialnorm, compre
        (16, 0x0B77),
        (2, strmtyp),
        (3, 0),
        (11, BYTES as u64 / 2 - 1),
        (2, fscod),
        (2, 0),
        (3, 1),
        (1, 0),
        (5, 16),
        (5, 31),
        (1, 0),
        // chanmape of a dependent substream
        (u32::from(strmtyp == 1), 0),
        // mixmdate, infomdate, convsync, addbsie
        (4, 0),
        // snroffststrg, and the eight flags of the frame, all 0
        (10, 0),
        // chexpstr D15, convexpstre, frmcsnroffst, frmfsnroffst
        (2, 1),
        (1, 0),
        (6, 0),
        (4, 0),
        // dynrnge, spxinu, chbwcod
        (2, 0),
        (6, 0),
        // the first exponent
        (4, 15),
    ] {
        w.put(bits, value);
    }
    // 73 coefficients in 24 groups of three differences, of 0 where the group is 62
    for _ in 0..24 {
        w.put(7, differences);
    }
    // gainrng, convsnroffste
    w.put(3, 0);
    let mut frame = w.into_bytes();
    frame.resize(BYTES, 0);
    fix_crcs(&mut frame).unwrap();
    frame
}

/// A stream of 256 samples is written as a file of none, to a file, to a pipe
/// and as the file of each channel; a second frame is written whole.
#[test]
fn r19_p8_a_stream_of_256_samples_is_a_file_of_none() {
    let frame = one_block();
    let dir = Dir::new();
    let input = dir.input(&frame);
    assert_eq!(pcm(&frame, &[]).0.len(), DELAY * 4);
    assert_eq!(pcm(&frame, &[DROP]), (Vec::new(), Some(0)));
    let two = [&frame[..], &frame].concat();
    let whole = pcm(&two, &[]).0;
    assert_eq!(whole.len(), 2 * DELAY * 4);
    assert!(pcm(&two, &[DROP]) == (whole[DELAY * 4..].to_vec(), Some(0)));
    for (k, args) in [
        &[][..],
        &["--json"],
        &["--split-mono"],
        &["--format", "w64"],
    ]
    .into_iter()
    .enumerate()
    {
        let out = dir.at(&format!("{k}.wav"));
        let line = ["decode", &input, "-o", &out, DROP];
        let ran = run(&[&line[..], args].concat(), None);
        assert_eq!(ran.status.code(), Some(0), "{args:?}: {}", said(&ran));
        assert_eq!(dir.files(&format!("{k}.")).len(), 1, "{args:?}");
        if k < 2 {
            let (channels, rate, data, _) = wave(&fs::read(&out).unwrap());
            assert_eq!((channels, rate, data.len()), (1, 48_000, 0));
        }
        if k == 1 {
            let length = length(&ran.stdout);
            assert_eq!(length["samples"], 0);
            assert_eq!(length["seconds"], json!(0.0));
            assert_eq!(length["dropped_delay_samples"], DELAY);
        }
    }
}

/// The samples of the one WAVE file or stream of floats `bytes`.
fn no_sample(bytes: &[u8]) -> bool {
    bytes.windows(4).any(|w| w == b"data") && bytes.ends_with(b"data\0\0\0\0")
        || bytes.ends_with(b"data\xFF\xFF\xFF\xFF")
}

/// An output that ends before the stream does is partial, and is there, where
/// all it would hold is the delay that was left out: the decode did come to
/// samples. Its record says what the record of the output with the delay says,
/// but for the length.
#[test]
fn r19_p8_a_cut_stream_of_256_samples_is_a_partial_output() {
    let (one, slow) = (one_block(), one_block_of(0, 1, 62));
    let two = fixture("eac3-20-48000.ec3");
    let mut second = [&one[..], &one[..40]].concat();
    second[..64].copy_from_slice(&programme_1(&one));
    let cut = [&one[..], &one[..40]].concat();
    let rate = [&one[..], &slow].concat();
    let split: &[&str] = &["--on-layout-change", "split"];
    for (what, stream, args, reason) in [
        ("cut", cut.clone(), &[][..], "input_cut"),
        ("cut mono", cut.clone(), &["--split-mono"], "input_cut"),
        ("rate", rate.clone(), &[], "layout_change"),
        (
            "channels",
            [&one[..], &two].concat(),
            &["--on-layout-change", "stop"],
            "layout_change",
        ),
        (
            "parts",
            [&rate[..], &one[..40]].concat(),
            split,
            "input_cut",
        ),
        (
            "members",
            [&one[..], &second].concat(),
            &["--programme", "all"],
            "input_cut",
        ),
    ] {
        for way in ["json", "events", "stdout"] {
            if way == "stdout" && matches!(what, "cut mono" | "parts" | "members") {
                continue;
            }
            let dir = Dir::new();
            let input = dir.input(&stream);
            let decode = |stem: &str, more: &[&str]| {
                let what = format!("{what} {way} {stem}");
                let (out, log) = (dir.at(&format!("{stem}.wav")), dir.at("log.jsonl"));
                let line = match way {
                    "json" => vec!["decode", &input, "-o", &out, "--json"],
                    "events" => vec!["decode", &input, "-o", &out, "--events", &log],
                    _ => vec!["decode", "-", "-o", "-", "--events", &log],
                };
                let ran = run(
                    &[&line[..], args, more].concat(),
                    (way == "stdout").then_some(&stream[..]),
                );
                assert_eq!(ran.status.code(), Some(7), "{what}: {}", said(&ran));
                let delivery = if way == "json" {
                    let report: Value = serde_json::from_slice(&ran.stdout).unwrap();
                    report["delivery"].clone()
                } else {
                    finish(&log)["delivery"].clone()
                };
                let outputs = if way == "stdout" {
                    vec![ran.stdout]
                } else {
                    dir.files(stem).into_iter().map(|(_, b)| b).collect()
                };
                (delivery, outputs)
            };
            let ((on, files), (off, whole)) = (decode("on", &[DROP]), decode("off", &[]));
            assert_eq!(on["status"], "partial", "{what} {way}: {on}");
            assert_eq!(on["reason"], reason, "{what} {way}: {on}");
            for same in ["status", "reason"] {
                assert_eq!(on[same], off[same], "{what} {way}: {on} {off}");
            }
            let listed = |d: &Value| d["files"].as_array().unwrap().len();
            assert_eq!(listed(&on), listed(&off), "{what} {way}: {on} {off}");
            assert_eq!(files.len(), whole.len(), "{what} {way}");
            assert_eq!(files.len(), listed(&on), "{what} {way}");
            assert!(files.iter().all(|f| no_sample(f)), "{what} {way}");
            assert_eq!(on["length"]["samples"], 0, "{what} {way}: {on}");
            assert!(on["length"]["dropped_delay_samples"].as_u64() >= Some(256));
        }
    }
}

/// `frame` as one of programme 1.
fn programme_1(frame: &[u8]) -> Vec<u8> {
    let mut frame = frame.to_vec();
    frame[2] |= 8;
    fix_crcs(&mut frame).unwrap();
    frame
}

/// The last record of a log.
fn finish(log: &str) -> Value {
    let log = fs::read_to_string(log).unwrap();
    serde_json::from_str(log.lines().last().unwrap()).unwrap()
}

/// What is said of lost frames is of what was written, to a file as to a pipe:
/// the number of samples, and whether there are any.
#[test]
fn r19_p8_what_is_said_of_lost_frames_is_of_what_was_written() {
    let one = one_block();
    let damaged = |mut frame: Vec<u8>| {
        *frame.last_mut().unwrap() ^= 0x5A;
        frame
    };
    let lost = damaged(one.clone());
    let none = "no audio was written; ";
    let concealed = "the output contains concealed syncframes; ";
    for (what, stream, samples, words) in [
        (
            "all lost",
            [unreadable(), lost.clone(), lost.clone()].concat(),
            512,
            "; 512 samples written\n",
        ),
        (
            "a dependent lost",
            [one.clone(), damaged(one_block_of(1, 0, 62))].concat(),
            0,
            none,
        ),
        (
            "another rate, a frame lost",
            [one.clone(), one_block_of(0, 1, 62), lost.clone()].concat(),
            0,
            none,
        ),
        ("some left", [one, lost].concat(), 256, concealed),
    ] {
        let dir = Dir::new();
        let (input, out) = (dir.input(&stream), dir.at("on.pcm"));
        let line = ["--format", "pcm", DROP];
        let to_file = run(&[&["decode", &input, "-o", &out][..], &line].concat(), None);
        let to_pipe = run(
            &[&["decode", "-", "-o", "-"][..], &line].concat(),
            Some(&stream),
        );
        assert_eq!(
            to_pipe.stdout.len(),
            samples * 4,
            "{what}: {}",
            said(&to_pipe)
        );
        let files = dir.files("on");
        assert_eq!(files.len(), 1, "{what}: {}", said(&to_file));
        assert_eq!(files[0].1.len(), samples * 4, "{what}");
        for ran in [to_file, to_pipe] {
            assert_eq!(ran.status.code(), Some(7), "{what}: {}", said(&ran));
            assert!(said(&ran).contains(words), "{what}: {}", said(&ran));
            if words == none {
                assert!(!said(&ran).contains(concealed), "{what}: {}", said(&ran));
            }
        }
    }
}

/// A decode from file to file without a report has its own way to the log.
#[test]
fn r19_p8_the_log_of_a_decode_from_file_to_file_has_the_count() {
    let dir = Dir::new();
    let input = dir.input(&fixture("eac3-20-48000.ec3"));
    let (out, log) = (dir.at("on.wav"), dir.at("log.jsonl"));
    let ran = run(
        &["decode", &input, "-o", &out, "--events", &log, DROP],
        None,
    );
    assert_eq!(ran.status.code(), Some(0), "{}", said(&ran));
    let length = &finish(&log)["delivery"]["length"];
    assert_eq!(length["dropped_delay_samples"], DELAY, "{length}");
    assert_eq!(length["samples"], 8 * 1536 - DELAY, "{length}");
}

/// The option is of the samples of an AC-3 family stream; everything else
/// refuses it before it writes anything, and leaves the files that are there
/// as they were.
#[test]
fn r19_p8_the_option_is_refused_where_there_is_no_delay_to_drop() {
    let (truehd, joc) = (fixture("truehd-20-44k.thd"), fixture("authored-scene.ec3"));
    let words = "--drop-decoder-delay leaves the first 256 samples";
    for (stream, args, words) in [
        (&truehd, &[][..], words),
        (&truehd, &["--json"], words),
        (&truehd, &["--format", "damf"], words),
        (&truehd, &["-p", "all"], "-p all decodes a TrueHD stream"),
        (
            &truehd,
            &["-p", "all", "--json"],
            "-p all decodes a TrueHD stream",
        ),
        (&joc, &["--format", "damf"], words),
        (&joc, &["--format", "damf", "--metadata-only"], words),
        (&joc, &["--format", "adm"], words),
        (&joc, &["--render", "7.1.4"], words),
    ] {
        for pipe in [false, true] {
            let dir = Dir::new();
            let input = dir.input(stream);
            let input = if pipe { "-" } else { &input };
            let line = ["decode", input, "-o", &dir.at("out"), DROP];
            let ran = run(&[&line[..], args].concat(), pipe.then_some(&stream[..]));
            assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
            assert!(said(&ran).contains(words), "{args:?}: {}", said(&ran));
            assert!(dir.files("out").is_empty(), "{args:?}");
            let there = [
                "out.wav",
                "out.atmos",
                "out.atmos.audio",
                "out.atmos.metadata",
                "out.p0.wav",
                "out.report",
            ];
            for name in there {
                fs::write(dir.at(name), name).unwrap();
            }
            let out = dir.at("out.wav");
            let report = dir.at("out.report");
            let line = ["decode", input, "-o", &out, "--report", &report, DROP];
            let ran = run(&[&line[..], args].concat(), pipe.then_some(&stream[..]));
            assert_eq!(ran.status.code(), Some(2), "{args:?}: {}", said(&ran));
            assert_eq!(dir.files("out").len(), there.len(), "{args:?}");
            for name in there {
                assert!(
                    fs::read(dir.at(name)).unwrap() == name.as_bytes(),
                    "{args:?} {name}"
                );
            }
        }
    }
}

/// The library refuses it of a TrueHD stream in the same words, whichever way
/// it is asked.
#[test]
fn r19_p8_the_library_refuses_it_of_a_truehd_stream() {
    use oadec_engine::api::{DROP_DELAY_IS_AC3_SAMPLES, PcmBytes, PcmOptions, decode_pcm};
    let options = PcmOptions {
        drop_decoder_delay: true,
        ..PcmOptions::default()
    };
    let source =
        oadec_engine::source::Source::memory("a TrueHD stream", fixture("truehd-20-44k.thd"));
    let mut sink = PcmBytes::default();
    let refused = decode_pcm(&source, &options, &mut sink, &mut std::io::sink()).unwrap_err();
    assert!(
        refused.to_string().contains(DROP_DELAY_IS_AC3_SAMPLES),
        "{refused:#}"
    );
    assert!(sink.bytes.is_empty());
}
