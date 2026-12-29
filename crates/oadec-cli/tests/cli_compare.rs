//! What `oadec compare` calls the same (round 19): a reference that holds
//! anything the decoded stream does not is never a match, however little
//! it is.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .output()
        .expect("run oadec")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A stream, the samples `decode` makes of it, and where to put references.
struct Case {
    dir: PathBuf,
    stream: PathBuf,
    samples: Vec<u8>,
    args: &'static [&'static str],
}

impl Case {
    fn new(tag: &str, stream: &str, decode: &[&str], args: &'static [&'static str]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oadec-cli-compare-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stream = fixture(stream);
        let pcm = dir.join("ours.pcm");
        let mut asked = vec!["decode", stream.to_str().unwrap(), "--format", "pcm", "-o"];
        asked.push(pcm.to_str().unwrap());
        asked.extend(decode);
        let run = oadec(&asked);
        assert_eq!(run.status.code(), Some(0), "{}", text(&run.stderr));
        let samples = std::fs::read(&pcm).unwrap();
        Self {
            dir,
            stream,
            samples,
            args,
        }
    }

    /// The exit code of `compare` against `reference`, and what it printed.
    fn compare(&self, reference: &[u8], extra: &[&str]) -> (Option<i32>, String) {
        let path = self.dir.join("reference.pcm");
        std::fs::write(&path, reference).unwrap();
        let mut asked = vec!["compare", self.stream.to_str().unwrap(), "-r"];
        asked.push(path.to_str().unwrap());
        asked.extend(self.args);
        asked.extend(extra);
        let run = oadec(&asked);
        (run.status.code(), text(&run.stdout))
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Eight channels of 24 bits: 24 bytes for one sample of every channel.
fn truehd(tag: &str) -> Case {
    Case::new(
        tag,
        "authored-scene.mlp",
        &["-p", "2"],
        &["--reference-format", "s24le"],
    )
}

/// Bytes after the last sample that make no whole sample of every channel
/// were divided away: the lengths agreed and the result was BIT-EXACT.
#[test]
fn truehd_bytes_left_over_at_the_end_are_a_difference() {
    let case = truehd("left-over");
    let end = case.samples.len();
    let (code, said) = case.compare(&case.samples, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("lengths agree"), "{said}");
    assert!(said.contains("result: BIT-EXACT"), "{said}");
    assert!(!said.contains("left over"), "{said}");
    // part of one channel's sample, one channel's sample, all but a byte
    for more in [1usize, 3, 23] {
        let longer = [&case.samples[..], &vec![0; more]].concat();
        let (code, said) = case.compare(&longer, &[]);
        assert_eq!(code, Some(7), "{more}: {said}");
        assert!(said.contains("result: DIFFERENT"), "{more}: {said}");
        assert!(!said.contains("lengths agree"), "{more}: {said}");
        let line = format!(
            "reference has {more} bytes left over from byte {end}: no whole sample of 8 channels"
        );
        assert!(said.contains(&line), "{more}: {said}");
    }
    // a whole sample more, and a part of one behind it
    let longer = [&case.samples[..], &[0; 26]].concat();
    let (code, said) = case.compare(&longer, &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("continues for 1 more samples"), "{said}");
    let line = format!("2 bytes left over from byte {}", end + 24);
    assert!(said.contains(&line), "{said}");
}

/// A header skipped too short leaves its last bytes in front of the samples
/// and as many over at the end; one skipped too far, a reference cut inside
/// a sample, and an empty one end early. The place is a byte of the file.
#[test]
fn truehd_a_wrong_skip_or_a_cut_reference_is_a_difference() {
    let case = truehd("skip");
    let headed = [&[0; 44][..], &case.samples].concat();
    let (code, said) = case.compare(&headed, &["--reference-skip", "44"]);
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = case.compare(&headed, &["--reference-skip", "41"]);
    assert_eq!(code, Some(7), "{said}");
    let line = format!("3 bytes left over from byte {}", headed.len() - 3);
    assert!(said.contains(&line), "{said}");
    assert!(!said.contains("lengths agree"), "{said}");
    let (code, said) = case.compare(&headed, &["--reference-skip", "47"]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("ended before the decoded stream"), "{said}");
    let (code, said) = case.compare(&case.samples[..case.samples.len() - 1], &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("ended before the decoded stream"), "{said}");
    let line = format!("2 bytes left over from byte {}", case.samples.len() - 3);
    assert!(said.contains(&line), "{said}");
    let (code, said) = case.compare(&[], &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("result: DIFFERENT"), "{said}");
    assert!(!said.contains("left over"), "{said}");
}

/// Six channels of 32-bit float: 24 bytes for one sample of every channel.
fn eac3(tag: &str) -> Case {
    Case::new(
        tag,
        "authored-scene.ec3",
        &["--no-dither"],
        &["--no-dither"],
    )
}

/// The same bytes left over, on the float comparison: they were divided
/// away and the result was a MATCH.
#[test]
fn eac3_bytes_left_over_at_the_end_are_a_difference() {
    let case = eac3("float-left-over");
    let end = case.samples.len();
    let (code, said) = case.compare(&case.samples, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("MATCH (within 1e-4)"), "{said}");
    assert!(!said.contains("Left over"), "{said}");
    assert!(!said.contains("Not finite"), "{said}");
    for more in [1usize, 4, 23, 26] {
        let longer = [&case.samples[..], &vec![0; more]].concat();
        let (code, said) = case.compare(&longer, &[]);
        assert_eq!(code, Some(7), "{more}: {said}");
        assert!(said.contains("DIFFERENT"), "{more}: {said}");
        assert!(!said.contains("(equal)"), "{more}: {said}");
        let line = format!(
            "{} bytes of the reference from byte {}: no whole sample of 6 channels",
            more % 24,
            end + more / 24 * 24
        );
        assert!(said.contains(&line), "{more}: {said}");
    }
    let (code, said) = case.compare(&case.samples[..end - 1], &["--reference-skip", "24"]);
    assert_eq!(code, Some(7), "{said}");
    let line = format!("23 bytes of the reference from byte {}:", end - 24);
    assert!(said.contains(&line), "{said}");
    let (code, said) = case.compare(&[], &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("DIFFERENT"), "{said}");
}

/// `samples` with `value` in the third channel of sample 1536, the first of
/// the second frame, and in the first channel of the sample behind it.
fn with_two(samples: &[u8], value: f32) -> Vec<u8> {
    let mut out = samples.to_vec();
    for at in [1536 * 24 + 8, 1537 * 24] {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    out
}

/// A sample of the reference that is not a finite number is no match: the
/// largest of a NaN and any difference is that difference, and an infinite
/// one leaves an SNR that is no number, so one of either was a MATCH.
#[test]
fn eac3_a_sample_that_is_not_finite_is_a_difference() {
    let case = eac3("not-finite");
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let (code, said) = case.compare(&with_two(&case.samples, value), &[]);
        assert_eq!(code, Some(7), "{value}: {said}");
        assert!(said.contains("DIFFERENT"), "{value}: {said}");
        assert!(!said.contains("MATCH"), "{value}: {said}");
        assert!(
            said.contains("2 samples of reference, the first at sample 1536 channel C"),
            "{value}: {said}"
        );
        assert!(!said.contains("samples of ours"), "{value}: {said}");
    }
    // nothing but them: no channel and no block has a deviation to give
    let all = f32::NAN.to_le_bytes().repeat(case.samples.len() / 4);
    let (code, said) = case.compare(&all, &["--worst", "2"]);
    assert_eq!(code, Some(7), "{said}");
    assert!(!said.contains("max |diff|"), "{said}");
    assert_eq!(said.matches("no sample compared").count(), 6, "{said}");
}

/// A reference a hundredth louder matches on its SNR, 40 dB, and not within
/// 1e-4; with a sample that is not finite in it, it does not.
#[test]
fn eac3_a_match_on_the_snr_takes_no_sample_that_is_not_finite() {
    let case = eac3("snr");
    let louder: Vec<u8> = case
        .samples
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|b| (f32::from_le_bytes(*b) * 1.01).to_le_bytes())
        .collect();
    let (code, said) = case.compare(&louder, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("MATCH (dither-level"), "{said}");
    for value in [f32::NAN, f32::INFINITY] {
        let (code, said) = case.compare(&with_two(&louder, value), &[]);
        assert_eq!(code, Some(7), "{value}: {said}");
        assert!(said.contains("DIFFERENT"), "{value}: {said}");
    }
}

/// A stream that carries programme 1 alone gives programme 0 no sample, and
/// a reference of none, or of a byte, was a MATCH with it.
#[test]
fn eac3_a_programme_without_a_sample_matches_nothing() {
    let mut case = eac3("no-programme");
    let mut stream = std::fs::read(&case.stream).unwrap();
    let mut at = 0;
    while at < stream.len() {
        let header = oadec_eac3::FrameHeader::parse(&stream[at..]).unwrap();
        let frame = &mut stream[at..at + header.frame_bytes];
        frame[2] = (frame[2] & !0x38) | (1 << 3);
        oadec_eac3::repair::fix_crcs(frame).unwrap();
        at += header.frame_bytes;
    }
    case.stream = case.dir.join("one.ec3");
    std::fs::write(&case.stream, stream).unwrap();
    for bytes in [0usize, 1, 4] {
        let (code, said) = case.compare(&vec![0; bytes], &[]);
        assert_eq!(code, Some(7), "{bytes}: {said}");
        assert!(said.contains("DIFFERENT"), "{bytes}: {said}");
        let line = format!("no sample decoded, reference {bytes} bytes");
        assert!(said.contains(&line), "{bytes}: {said}");
        assert!(!said.contains("(equal)"), "{bytes}: {said}");
        assert!(!said.contains("0 channels"), "{bytes}: {said}");
    }
    let (code, said) = case.compare(&case.samples, &["--programme", "1"]);
    assert_eq!(code, Some(0), "{said}");
}

/// More bytes to skip than the reference has are an error of the command
/// line, exit 2, of either family; as many as it has leave an empty one.
#[test]
fn a_skip_past_the_end_of_the_reference_is_refused() {
    for case in [truehd("past-the-end"), eac3("float-past-the-end")] {
        for (skip, exit) in [("100", 7), ("101", 2)] {
            let (code, said) = case.compare(&[0; 100], &["--reference-skip", skip]);
            assert_eq!(code, Some(exit), "{skip}: {said}");
            assert_eq!(said.contains("DIFFERENT"), exit == 7, "{skip}: {said}");
        }
    }
}

/// The bytes of a fixture of `oadec-eac3`.
fn eac3_fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-eac3/tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// `stream` in `dir`, and the samples and the exit code `decode` with `args`
/// gives of it. What stops at a change of sampling frequency is under its
/// partial name, and there alone.
fn decoded(dir: &Path, stream: &[u8], args: &[&str]) -> (PathBuf, Vec<u8>, Option<i32>) {
    let (input, pcm) = (dir.join("in.bin"), dir.join("out.pcm"));
    let partial = dir.join("out.partial.pcm");
    for old in [&pcm, &partial] {
        let _ = std::fs::remove_file(old);
    }
    std::fs::write(&input, stream).unwrap();
    let ends = ["--format", "pcm", "-o", pcm.to_str().unwrap()];
    let run = oadec(&[&["decode", input.to_str().unwrap()], args, &ends].concat());
    assert!(pcm.exists() != partial.exists(), "{}", text(&run.stderr));
    let written = if pcm.exists() { pcm } else { partial };
    (input, std::fs::read(written).unwrap(), run.status.code())
}

/// No reference holds two sampling frequencies. Where the stream changes to
/// another, one that has the samples of both parts agrees in all of them and
/// is no match; nor is what `decode` writes, the part before the change, whose
/// length is the place the run gives. The first part alone still matches.
#[test]
fn eac3_a_change_of_the_sampling_frequency_is_never_a_match() {
    let mut case = eac3("rate");
    case.args = &[];
    let dir = case.dir.clone();
    let part = |rate: u32| eac3_fixture(&format!("eac3-20-{rate}.ec3"));
    for (from, to) in [(48_000, 44_100), (44_100, 32_000), (32_000, 48_000)] {
        let (_, first, _) = decoded(&dir, &part(from), &[]);
        let (_, second, _) = decoded(&dir, &part(to), &[]);
        let there = [part(from), part(to)].concat();
        let (stream, written, code) = decoded(&dir, &there, &[]);
        assert_eq!((written == first, code), (true, Some(7)), "{from} {to}");
        case.stream = stream;
        let place = format!(
            "Rate changes:      1, the first at sample {} (byte {}): from {from} Hz to {to} Hz",
            first.len() / 8,
            part(from).len()
        );
        // the samples of both parts, each decoded alone
        let both = [&first[..], &second].concat();
        let (code, said) = case.compare(&both, &[]);
        assert_eq!(code, Some(7), "{from} {to}: {said}");
        assert!(said.contains(&place), "{from} {to}: {said}");
        assert!(said.contains("(equal)"), "{from} {to}: {said}");
        assert!(
            said.contains("DIFFERENT (the samples agree"),
            "{from} {to}: {said}"
        );
        assert!(!said.contains("MATCH"), "{from} {to}: {said}");
        // the first part alone, and a second that is another
        let other = [&first[..], &vec![0x3e; second.len()]].concat();
        for reference in [&first, &other] {
            let (code, said) = case.compare(reference, &[]);
            assert_eq!(code, Some(7), "{from} {to}: {said}");
            assert!(said.contains(&place), "{from} {to}: {said}");
            assert!(said.lines().any(|l| l.ends_with(" DIFFERENT")), "{said}");
        }
    }
    // and back: two changes, the first of them placed
    let there = [part(48_000), part(44_100), part(48_000)].concat();
    let (_, whole, _) = decoded(&dir, &there, &["--on-layout-change", "stop"]);
    case.stream = decoded(&dir, &there, &[]).0;
    let (_, said) = case.compare(&whole, &[]);
    let place = format!("2, the first at sample {} ", whole.len() / 8);
    assert!(said.contains(&place), "{said}");
    // one rate: nothing is said of it
    let (stream, samples, _) = decoded(&dir, &part(44_100), &[]);
    case.stream = stream;
    let (code, said) = case.compare(&samples, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("MATCH (within 1e-4)"), "{said}");
    assert!(!said.contains("Rate changes"), "{said}");
}

/// A TrueHD stream that changes its sampling frequency is not judged at all.
#[test]
fn truehd_a_change_of_the_sampling_frequency_is_an_error() {
    let mut case = truehd("one-rate");
    case.args = &["-p", "0", "--reference-format", "s24le"];
    let read = |name: &str| std::fs::read(fixture(name)).unwrap();
    let there = [read("truehd-20-192k.thd"), read("truehd-20-176k.thd")].concat();
    let (stream, first, _) = decoded(&case.dir, &there, &["-p", "0"]);
    case.stream = stream;
    let (code, said) = case.compare(&first, &[]);
    assert_eq!(code, Some(2), "{said}");
    assert!(!said.contains("BIT-EXACT"), "{said}");
}

/// Under `--core-only` the channels that may change are those of the core, as
/// for `decode --core-only`, and so is the verdict: a dependent substream that
/// leaves around the same core is no fault of what is compared.
#[test]
fn eac3_the_core_alone_has_the_verdict_of_its_decode() {
    let mut case = eac3("core");
    case.args = &["--core-only"];
    let whole = eac3_fixture("eac3-71-tones.ec3");
    let mut stream = Vec::new();
    let (mut at, mut group) = (0, 0);
    while at < whole.len() {
        let header = oadec_eac3::FrameHeader::parse(&whole[at..]).unwrap();
        let dependent = header.stream_type == oadec_eac3::StreamType::Dependent;
        if !dependent {
            group += 1;
        }
        if !dependent || group <= 8 {
            stream.extend_from_slice(&whole[at..at + header.frame_bytes]);
        }
        at += header.frame_bytes;
    }
    let (stream, samples, code) = decoded(&case.dir, &stream, &["--core-only"]);
    assert_eq!(code, Some(0));
    case.stream = stream;
    let (code, said) = case.compare(&samples, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("MATCH (within 1e-4)"), "{said}");
}
