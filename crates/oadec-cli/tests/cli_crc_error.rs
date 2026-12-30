//! A failed E-AC-3 checksum keeps its place in the programme while the
//! decoder disregards the frame body, including its object metadata.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::{FrameHeader, StreamType, Syntax, frame::crc_ok};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

fn run(args: &[&str], pipe: Option<&[u8]>) -> Output {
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
    std::thread::scope(|scope| {
        if let Some(bytes) = pipe {
            let mut input = child.stdin.take().unwrap();
            scope.spawn(move || input.write_all(bytes).unwrap());
        }
        child.wait_with_output().unwrap()
    })
}

fn status(result: &Output, code: i32) -> String {
    let text = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(code), "{text}");
    text.into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-crc-error-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn frames(mut bytes: &[u8]) -> Vec<(FrameHeader, &[u8])> {
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        let h = FrameHeader::parse(bytes).unwrap();
        let (frame, rest) = bytes.split_at(h.frame_bytes);
        frames.push((h, frame));
        bytes = rest;
    }
    frames
}

fn damage(frame: &mut [u8], body: bool) {
    let h = FrameHeader::parse(frame).unwrap();
    let at = if body { 6 } else { frame.len() - 1 };
    frame[at] ^= 1;
    assert!(!crc_ok(frame, &h));
}

fn pcm(dir: &Path, source: &[u8], extra: &[&str], code: i32) -> Vec<u8> {
    let input = dir.join("in.ec3");
    let output = dir.join("out.pcm");
    std::fs::write(&input, source).unwrap();
    let mut args = vec![
        "decode",
        path(&input),
        "--format",
        "pcm",
        "-o",
        path(&output),
    ];
    args.extend_from_slice(extra);
    let result = run(&args, None);
    let said = status(&result, code);
    if code == 7 && !extra.contains(&"decode") {
        assert!(said.contains("concealed after CRC failure"), "{said}");
        assert!(!said.contains("whose skip fields held no EMDF"), "{said}");
    }
    std::fs::read(output).unwrap()
}

const SCENE: &str = "tests/fixtures/authored-scene.ec3";

#[test]
fn checksum_errors_keep_every_block_and_ignore_the_body() {
    let dir = temp("block-counts");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let clean = frames(&source);
    let good = clean[0].1;
    for (code, blocks) in [(0, 1), (1, 2), (2, 3), (3, 6)] {
        let mut a = good.to_vec();
        a[4] = (a[4] & !0x30) | (code << 4);
        let last = a.len() - 1;
        if crc_ok(&a, &FrameHeader::parse(&a).unwrap()) {
            a[last] ^= 1;
        }
        let mut b = a.clone();
        let body = b.len() / 2;
        b[6..body].fill(0xff);
        let damaged = |bad: &[u8]| [bad, good, good, bad, bad, good, bad].concat();
        let a = damaged(&a);
        let b = damaged(&b);
        let expected_len = 7 * 1536 * 6 * 4;
        let file = pcm(&dir, &a, &[], 7);
        assert_eq!(file.len(), expected_len, "{blocks} blocks");
        assert!(
            file[..blocks * 256 * 6 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&b| f32::from_le_bytes(b) == 0.0)
        );
        assert_eq!(pcm(&dir, &b, &[], 7), file, "{blocks} blocks");
        let pipe = run(&["decode", "-", "--format", "pcm", "-o", "-"], Some(&b));
        assert!(status(&pipe, 7).contains("4 E-AC-3 syncframes concealed"));
        assert_eq!(pipe.stdout, file, "{blocks} blocks");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_damaged_dependent_preserves_the_layout_and_the_core() {
    let dir = temp("dependent");
    let source = std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3")).unwrap();
    let frames = frames(&source);
    let groups = frames[..12].as_chunks::<2>().0;
    let mut clean = Vec::new();
    let mut tail_errors = Vec::new();
    let mut body_errors = Vec::new();
    for (i, g) in groups.iter().enumerate() {
        assert_eq!(g[1].0.stream_type, StreamType::Dependent);
        clean.extend_from_slice(g[0].1);
        clean.extend_from_slice(g[1].1);
        for (to, body) in [(&mut tail_errors, false), (&mut body_errors, true)] {
            to.extend_from_slice(g[0].1);
            let mut dependent = g[1].1.to_vec();
            if [0, 2, 3, 5].contains(&i) {
                damage(&mut dependent, body);
            }
            to.extend(dependent);
        }
    }
    let core = pcm(&dir, &clean, &["--core-only"], 0);
    assert_eq!(pcm(&dir, &body_errors, &["--core-only"], 7), core);
    let full = pcm(&dir, &clean, &[], 0);
    let concealed = pcm(&dir, &tail_errors, &[], 7);
    assert_eq!(concealed.len(), full.len());
    assert_ne!(concealed, full);
    assert_eq!(pcm(&dir, &body_errors, &[], 7), concealed);
    let stream_core = pcm(&dir, &clean, &["--core-only", "--order", "stream"], 0);
    let stream_concealed = pcm(&dir, &body_errors, &["--order", "stream"], 7);
    for i in [0, 2, 3, 5] {
        let start = i * 1536 + 256;
        let end = (i + 1) * 1536;
        let core = &stream_core[start * 24..end * 24];
        let full = &stream_concealed[start * 32..end * 32];
        assert!(
            full.as_chunks::<32>()
                .0
                .iter()
                .zip(core.as_chunks::<24>().0)
                .all(|(a, b)| &a[..24] == b.as_slice())
        );
    }
    // Layout and PCM also survive the programme lane that opens a file from
    // its first group and the decorrelation path that looks at its neighbour.
    let output = dir.join("all.pcm");
    let all = run(
        &[
            "decode",
            "-",
            "--format",
            "pcm",
            "--programme",
            "all",
            "-o",
            path(&output),
        ],
        Some(&body_errors),
    );
    status(&all, 7);
    assert_eq!(std::fs::read(dir.join("all.g0.pcm")).unwrap(), concealed);
    assert_eq!(
        pcm(&dir, &body_errors, &["--decorrelate"], 7),
        pcm(&dir, &tail_errors, &["--decorrelate"], 7),
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn accepted_crc_bad_headers_cannot_move_or_split_the_programme() {
    let dir = temp("accepted-headers");
    let source = std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3")).unwrap();
    let parts = frames(&source);
    let parts = &parts[..24];
    let source: Vec<u8> = parts
        .iter()
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect();
    let options = ["--no-dither", "--no-tpnp", "--on-layout-change", "split"];
    let clean = pcm(&dir, &source, &options, 0);
    let boundary = 5 * 1536 * 8 * 4;
    let after_overlap = (6 * 1536 + 256) * 8 * 4;
    for at in [10, 11] {
        let offset = parts[..at]
            .iter()
            .map(|(_, bytes)| bytes.len())
            .sum::<usize>();
        for (byte, mask) in [
            (2, 0x08),
            (2, 0x40),
            (2, if at == 10 { 0x80 } else { 0xc0 }),
            (4, 0x01),
            (4, 0x08),
            (4, 0x10),
            (4, 0x40),
        ] {
            let mut damaged = source.clone();
            damaged[offset + byte] ^= mask;
            let frame = &damaged[offset..offset + parts[at].0.frame_bytes];
            assert!(!crc_ok(frame, &FrameHeader::parse(frame).unwrap()));
            let actual = pcm(&dir, &damaged, &options, 7);
            let case = format!("frame {at}, byte {byte}, mask {mask:02x}");
            assert_eq!(actual.len(), clean.len(), "{case}");
            assert!(actual[..boundary] == clean[..boundary], "before {case}");
            assert!(
                actual[after_overlap..] == clean[after_overlap..],
                "after {case}"
            );
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "{case}");
            let json = run(
                &[
                    "decode",
                    "-",
                    "--format",
                    "pcm",
                    "--json",
                    "-o",
                    path(&dir.join("out.pcm")),
                ],
                Some(&damaged),
            );
            status(&json, 7);
            let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            assert_eq!(report["crc_concealed_syncframes"], 1, "{case}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_reserved_stream_type_is_a_sync_error_and_keeps_its_place() {
    let mut source =
        std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3")).unwrap();
    let parts = frames(&source);
    let offset = parts[..11]
        .iter()
        .map(|(_, bytes)| bytes.len())
        .sum::<usize>();
    let end = offset + parts[11].1.len();
    source[offset + 2] ^= 0x80;
    assert!(FrameHeader::parse(&source[offset..end]).is_err());
    let args = ["decode", "-", "--format", "pcm", "-o", "-"];
    let default = run(&args, Some(&source));
    let legacy = run(
        &[&args[..], &["--on-crc-error", "decode"]].concat(),
        Some(&source),
    );
    let said = status(&default, 7);
    status(&legacy, 7);
    assert!(said.contains("sync errors"), "{said}");
    assert!(!said.contains("concealed after CRC failure"), "{said}");
    // the header of its place makes the checksum hold: a frame is there, and
    // the default policy withholds it as one whose checksum fails
    source[offset + 2] ^= 0x80;
    source[end - 1] ^= 1;
    let failing = run(&args, Some(&source));
    status(&failing, 7);
    assert!(default.stdout == failing.stdout);
    assert!(default.stdout != legacy.stdout);
}

/// A frame whose header reads as AC-3 of the same size, its body damaged too,
/// is concealed as one whose checksum alone fails, wherever it is. Its
/// channels used to end a decode to standard output.
#[test]
fn a_frame_that_reads_as_ac3_does_not_change_the_channels() {
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let parts = frames(&source);
    let args = ["decode", "-", "--format", "pcm", "-o", "-"];
    for at in [1, 3, 20] {
        let offset = parts[..at].iter().map(|(_, b)| b.len()).sum::<usize>();
        let end = offset + parts[at].1.len();
        let mut failing = source.clone();
        failing[end - 1] ^= 1;
        let mut misled = failing.clone();
        // 448 kbit/s at 48 kHz, 5.1
        misled[offset + 4..offset + 7].copy_from_slice(&[0x1E, 0x40, 0xE1]);
        let header = FrameHeader::parse(&misled[offset..end]).unwrap();
        assert_eq!(header.syntax, Syntax::Ac3);
        assert_eq!(header.frame_bytes, end - offset);
        let (failing, misled) = (run(&args, Some(&failing)), run(&args, Some(&misled)));
        status(&failing, 7);
        status(&misled, 7);
        assert!(misled.stdout == failing.stdout, "frame {at}");
    }
}

#[test]
fn an_eac3_body_is_withheld_even_with_an_ac3_template() {
    let dir = temp("ac3-template");
    let ac3 = std::fs::read(fixture("../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3")).unwrap();
    let eac3 = std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3")).unwrap();
    let ac3 = frames(&ac3);
    let eac3 = frames(&eac3);
    let core = &ac3[..8];
    let surround = |bad: &[u8]| {
        core.iter()
            .map(|(_, f)| *f)
            .chain([bad])
            .chain(eac3[1..8].iter().map(|(_, f)| *f))
            .collect::<Vec<_>>()
            .concat()
    };
    let mut first = eac3[0].1.to_vec();
    damage(&mut first, false);
    let mut second = first.clone();
    second[8..].fill(0);
    assert!(!crc_ok(&second, &eac3[0].0));
    let a = pcm(&dir, &surround(&first), &[], 7);
    assert_eq!(a.len(), 16 * 1536 * 2 * 4);
    assert!(a == pcm(&dir, &surround(&second), &[], 7));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_lost_frame_or_departing_dependent_cannot_move_the_next_damaged_slot() {
    let dir = temp("shifted-slot");
    let source = std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3")).unwrap();
    let parts = frames(&source);
    for (lost, damaged) in [(17, 18), (16, 17)] {
        let mut bytes = Vec::new();
        for (i, (_, frame)) in parts[..32].iter().enumerate() {
            if i != lost {
                let mut copy = frame.to_vec();
                if i == damaged {
                    damage(&mut copy, false);
                }
                bytes.extend(copy);
            }
        }
        let core_lost = lost == 16;
        let split: &[&str] = if core_lost {
            &["--on-layout-change", "split"]
        } else {
            &[]
        };
        let out = pcm(&dir, &bytes, split, 7);
        assert_eq!(out.len(), (16 - usize::from(core_lost)) * 1536 * 8 * 4);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }
    let mut bytes = parts[..16]
        .iter()
        .map(|(_, f)| *f)
        .collect::<Vec<_>>()
        .concat();
    for (i, (_, frame)) in parts[16..32].iter().step_by(2).enumerate() {
        let mut copy = frame.to_vec();
        if i == 1 {
            damage(&mut copy, false);
        }
        bytes.extend(copy);
    }
    let out = pcm(&dir, &bytes, &[], 7);
    assert_eq!(out.len(), 16 * 1536 * 8 * 4);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn early_programme_id_errors_keep_their_duration() {
    let dir = temp("early-id");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let parts = frames(&source);
    for index in [0, 1] {
        let mut bytes = source.clone();
        let at = parts[..index].iter().map(|(_, b)| b.len()).sum::<usize>();
        bytes[at + 2] ^= 8;
        assert_eq!(pcm(&dir, &bytes, &[], 7).len(), parts.len() * 1536 * 6 * 4);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_overflow_keeps_silence_and_leaves_another_programme_alone() {
    let dir = temp("prefix-overflow");
    let surround =
        std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3")).unwrap();
    let stereo =
        std::fs::read(fixture("../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3")).unwrap();
    let surround = frames(&surround);
    let stereo = frames(&stereo);
    for count in [63, 126] {
        let mut bad = Vec::new();
        let mut interleaved = Vec::new();
        let mut good = Vec::new();
        for i in 0..count + 6 {
            let start = bad.len();
            for (_, frame) in &surround[2 * (i % 16)..][..2] {
                let mut copy = frame.to_vec();
                if i < count {
                    damage(&mut copy, false);
                }
                bad.extend(copy);
            }
            interleaved.extend(&bad[start..]);
            let mut sibling = stereo[i % stereo.len()].1.to_vec();
            sibling[2] |= 8;
            oadec_eac3::repair::fix_crcs(&mut sibling).unwrap();
            interleaved.extend(&sibling);
            good.extend(sibling);
        }
        let out = pcm(&dir, &bad, &["--on-layout-change", "split"], 7);
        assert_eq!(out.len(), (count + 6) * 1536 * 8 * 4);
        assert!(out[..count * 1536 * 8 * 4].iter().all(|&v| v == 0));
        let selected = ["--programme", "1"];
        assert!(pcm(&dir, &good, &selected, 0) == pcm(&dir, &interleaved, &selected, 0));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two short damaged syncframes that have room together, and not the first
/// alone, are told as damaged frames in the middle of a stream are.
#[test]
fn r20_p8_a_beginning_with_room_is_told_frame_by_frame() {
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let sound = frames(&source);
    let mut bytes = Vec::new();
    for size in [94, 100] {
        let mut short = vec![0; size];
        short[..6].copy_from_slice(&sound[0].1[..6]);
        short[2..4].copy_from_slice(&[0, size as u8 / 2 - 1]);
        bytes.extend(short);
    }
    for (_, frame) in &sound[..4] {
        bytes.extend_from_slice(frame);
    }
    let dir = temp("beginning-with-room");
    let out = dir.join("out.pcm");
    let args = ["decode", "-", "--format", "pcm", "--json", "-o", path(&out)];
    let json = run(&args, Some(&bytes));
    let said = status(&json, 7);
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["units"], 6, "{report}");
    assert_eq!(report["first_problem"], "frame 0: CRC failure", "{report}");
    assert_eq!(report["crc_concealed_syncframes"], 2, "{report}");
    for not in ["supplied no audio", "left out"] {
        assert!(!said.contains(not) && !report.to_string().contains(not));
    }
    assert_eq!(std::fs::read(&out).unwrap().len(), 6 * 1536 * 6 * 4);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Damaged syncframes of eight bytes before the first sound one each say 1536
/// samples: the output has 16 samples of silence for each byte of them, and
/// what is left out is said, in a decode of the channels and of the objects.
#[test]
fn r20_p8_a_few_damaged_bytes_do_not_begin_with_hours_of_silence() {
    let dir = temp("short-beginning");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let sound = frames(&source);
    let mut short = [0; 8];
    short[..6].copy_from_slice(&sound[0].1[..6]);
    short[2..4].copy_from_slice(&[0, 3]);
    assert!(!crc_ok(&short, &FrameHeader::parse(&short).unwrap()));
    for (count, silence, dropped) in [(62, 7936, 87_296), (1000, 128_000, 1_408_000)] {
        let mut bytes = short.repeat(count);
        bytes.extend([sound[0].1, sound[1].1].concat());
        let input = dir.join("in.ec3");
        let pcm = dir.join("out.pcm");
        std::fs::write(&input, &bytes).unwrap();
        let args = ["decode", path(&input), "--format", "pcm", "-o", path(&pcm)];
        let said = status(&run(&args, None), 7);
        let left_out = format!("{dropped} samples of silence at the beginning left out");
        assert!(said.contains(&left_out), "{said}");
        let samples = std::fs::read(&pcm).unwrap();
        assert_eq!(samples.len(), (silence + 2 * 1536) * 6 * 4);
        assert!(samples[..silence * 6 * 4].iter().all(|&v| v == 0));

        let base = dir.join("set");
        let args = [
            "decode",
            path(&input),
            "--format",
            "damf",
            "-o",
            path(&base),
        ];
        let said = status(&run(&args, None), 7);
        let too_few = format!("their bytes are too few for {dropped} of them");
        assert!(said.contains(&too_few), "{said}");
        let caf = std::fs::read(base.with_extension("atmos.audio")).unwrap();
        let row = u32::from_be_bytes(caf[36..40].try_into().unwrap()) as usize;
        assert_eq!((caf.len() - 68) / row, silence + 2 * 1536 - 256);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn skipped_joc_dependents_do_not_report_an_emdf_failure() {
    let dir = temp("skipped-joc");
    let source = std::fs::read(fixture("../oadec-eac3/tests/fixtures/joc-512-tones.ec3")).unwrap();
    let parts = frames(&source);
    let mut bytes = Vec::new();
    for i in 0..69 {
        let j = if i < 63 { i % 8 } else { i - 55 };
        bytes.extend_from_slice(parts[2 * j].1);
        let mut dependent = parts[2 * j + 1].1.to_vec();
        if i < 63 {
            damage(&mut dependent, false);
        }
        bytes.extend(dependent);
    }
    let base = dir.join("output");
    let result = run(
        &["decode", "-", "--format", "damf", "-o", path(&base)],
        Some(&bytes),
    );
    let said = status(&result, 7);
    assert!(said.contains("63 E-AC-3 syncframes concealed"), "{said}");
    assert!(!said.contains("EMDF container did not open"), "{said}");
    let caf = std::fs::read(base.with_extension("atmos.audio")).unwrap();
    let row = u32::from_be_bytes(caf[36..40].try_into().unwrap()) as usize;
    // Object delivery removes one block of decoder delay.
    assert_eq!((caf.len() - 68) / row, 69 * 1536 - 256);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_damaged_dependent_prefix_waits_for_the_real_layout() {
    let dir = temp("long-prefix");
    for (fixture_name, modes) in [
        ("eac3-71-tones.ec3", &[&["--format", "pcm"][..]][..]),
        (
            "joc-512-tones.ec3",
            &[
                &["--format", "damf"][..],
                &["--format", "pcm", "--render", "7.1.4"],
            ][..],
        ),
    ] {
        let source = std::fs::read(fixture(&format!(
            "../oadec-eac3/tests/fixtures/{fixture_name}"
        )))
        .unwrap();
        let parts = frames(&source);
        for bad in [1, 4, 5, 40] {
            let mut clean = Vec::new();
            let mut damaged = Vec::new();
            for (i, pair) in parts[..2]
                .as_chunks::<2>()
                .0
                .iter()
                .cycle()
                .take(bad)
                .chain(parts[2..12].as_chunks::<2>().0)
                .enumerate()
            {
                clean.extend(pair[0].1);
                clean.extend(pair[1].1);
                damaged.extend(pair[0].1);
                let mut dep = pair[1].1.to_vec();
                if i < bad {
                    damage(&mut dep, false);
                }
                damaged.extend(dep);
            }
            for mode in modes {
                let decode = |source: &[u8], code| {
                    let output = dir.join("out");
                    let result = run(
                        &[&["decode", "-", "-o", path(&output)][..], mode].concat(),
                        Some(source),
                    );
                    let said = status(&result, code);
                    if code == 7 {
                        assert!(
                            said.contains(&format!("{bad} E-AC-3 syncframes concealed")),
                            "{said}"
                        );
                    }
                    if mode.contains(&"damf") {
                        let caf = std::fs::read(output.with_extension("atmos.audio")).unwrap();
                        if code == 7 {
                            let row = u32::from_be_bytes(caf[36..40].try_into().unwrap()) as usize;
                            let first = 68 + bad * 1536 * row;
                            assert!(caf[68..first].iter().all(|&v| v == 0));
                            let peak = |bytes: &[u8]| {
                                bytes
                                    .as_chunks::<3>()
                                    .0
                                    .iter()
                                    .map(|&[a, b, c]| {
                                        i32::from_be_bytes([a, b, c, 0]).unsigned_abs() >> 8
                                    })
                                    .max()
                                    .unwrap()
                            };
                            let entry = peak(&caf[first..first + row]);
                            let window = peak(&caf[first..first + 256 * row]);
                            assert!(window > 0 && entry * 100 < window, "{entry} / {window}");
                        }
                        caf.len() as u64
                    } else {
                        std::fs::metadata(output).unwrap().len()
                    }
                };
                assert_eq!(
                    decode(&damaged, 7),
                    decode(&clean, 0),
                    "{fixture_name}, {bad}, {mode:?}"
                );
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dependent_replacements_use_the_core_overlap_at_both_joins() {
    let dir = temp("replacement-overlap");
    for (name, channels) in [("eac3-71-tones.ec3", [3, 4]), ("joc-512-tones.ec3", [0, 2])] {
        let bytes =
            std::fs::read(fixture(&format!("../oadec-eac3/tests/fixtures/{name}"))).unwrap();
        let parts = frames(&bytes);
        let offset = parts[..21].iter().map(|(_, b)| b.len()).sum::<usize>();
        let mut damaged = bytes.clone();
        damage(&mut damaged[offset..offset + parts[21].1.len()], false);
        let samples = |bytes, code| {
            pcm(
                &dir,
                bytes,
                &["--no-dither", "--no-tpnp", "--order", "stream"],
                code,
            )
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&sample| f32::from_le_bytes(sample))
            .collect::<Vec<_>>()
        };
        let clean = samples(&bytes, 0);
        let concealed = samples(&damaged, 7);
        for channel in channels {
            let at = |pcm: &[f32], n: usize| pcm[n * 8 + channel];
            let step = |pcm: &[f32], n| (at(pcm, n) - at(pcm, n - 1)).abs();
            let largest = (1..clean.len() / 8)
                .map(|n| step(&clean, n))
                .fold(0.0f32, f32::max);
            for n in [10 * 1536, 11 * 1536] {
                assert!(
                    step(&concealed, n) <= 2.0 * largest,
                    "{name}, channel {channel}, sample {n}"
                );
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_entirely_damaged_stream_reports_crc_without_opening_pcm() {
    let dir = temp("all-damaged");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let parts = frames(&source);
    let mut broken = Vec::new();
    for (_, bytes) in &parts[..4] {
        let mut frame = bytes.to_vec();
        damage(&mut frame, false);
        broken.extend(frame);
    }
    let output = dir.join("output.pcm");
    let result = run(
        &["decode", "-", "--format", "pcm", "-o", path(&output)],
        Some(&broken),
    );
    let said = status(&result, 7);
    assert!(said.contains("4 E-AC-3 syncframes concealed"), "{said}");
    assert!(
        said.contains("no audio was written; `--on-crc-error decode`"),
        "{said}"
    );
    assert!(!said.contains("no decodable frames"), "{said}");
    assert!(!output.exists());
    for programme in ["0", "all"] {
        let result = run(
            &[
                "decode",
                "-",
                "--format",
                "pcm",
                "-o",
                path(&output),
                "--programme",
                programme,
            ],
            Some(&broken),
        );
        let said = status(&result, 2);
        assert!(said.contains("4 E-AC-3 syncframes failed CRC"), "{said}");
        assert!(!output.exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn enhanced_coupling_lookahead_releases_a_concealed_last_frame() {
    let dir = temp("enhanced-coupling");
    let output = dir.join("enhanced.ec3");
    status(
        &run(
            &[
                "eac3-ecpl-inject",
                path(&fixture(SCENE)),
                "-o",
                path(&output),
            ],
            None,
        ),
        0,
    );
    let source = std::fs::read(output).unwrap();
    let frames = frames(&source);
    let source = frames[..5]
        .iter()
        .flat_map(|(_, b)| b.iter().copied())
        .collect::<Vec<_>>();
    let want = pcm(&dir, &source, &[], 0);
    let replace = |body| {
        let mut result = source.clone();
        let at = source.len() - frames[4].1.len() - frames[3].1.len();
        let end = at + frames[3].1.len();
        damage(&mut result[at..end], body);
        damage(&mut result[end..], body);
        result
    };
    let tail = pcm(&dir, &replace(false), &[], 7);
    assert_eq!(tail.len(), want.len());
    assert_eq!(pcm(&dir, &replace(true), &[], 7), tail);
    assert_ne!(want, tail);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn object_deliveries_keep_timing_without_using_damaged_metadata() {
    let dir = temp("object-deliveries");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let scene = frames(&source);
    let replace = |body| {
        let mut copied = Vec::new();
        for (i, &(_, frame)) in scene[..7].iter().enumerate() {
            let mut f = frame.to_vec();
            if [0, 1, 4, 6].contains(&i) {
                damage(&mut f, body);
            }
            copied.extend(f);
        }
        copied
    };
    let a = replace(false);
    let b = replace(true);
    let clean = scene[..7]
        .iter()
        .flat_map(|(_, b)| b.iter().copied())
        .collect::<Vec<_>>();
    for (options, suffixes) in [
        (
            &["--format", "damf"][..],
            &["atmos.audio", "atmos.metadata"][..],
        ),
        (
            &["--format", "damf", "--metadata-only"],
            &["atmos.metadata"],
        ),
        (&["--format", "adm"], &["wav"]),
        (&["--format", "pcm", "--render", "7.1.4"], &["pcm"]),
    ] {
        let base = dir.join("objects");
        let read = |bytes: &[u8], code| {
            let output = if suffixes == ["pcm"] {
                base.with_extension(suffixes[0])
            } else {
                base.clone()
            };
            let mut args = vec!["decode", "-", "-o", path(&output)];
            args.extend_from_slice(options);
            let result = run(&args, Some(bytes));
            let said = status(&result, code);
            if code == 7 {
                assert!(said.contains("4 E-AC-3 syncframes concealed"), "{said}");
                assert!(!said.contains("container did not open"), "{said}");
            }
            suffixes
                .iter()
                .map(|s| {
                    let file = base.with_extension(s);
                    std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
                })
                .collect::<Vec<_>>()
        };
        let concealed = read(&a, 7);
        assert_eq!(concealed, read(&b, 7), "{options:?}");
        let intact = read(&clean, 0);
        if suffixes == ["pcm"] || suffixes[0] == "atmos.audio" {
            assert_eq!(concealed[0].len(), intact[0].len(), "{options:?}");
            assert_ne!(concealed[0], intact[0], "{options:?}");
        }
        if suffixes[0] == "atmos.audio" {
            // The DAMF CAF descriptor has one sample frame per packet.
            // Check its PCM clock directly, before a render applies events.
            let caf = &concealed[0];
            assert_eq!(&caf[..4], b"caff");
            assert_eq!(&caf[52..56], b"data");
            let row = u32::from_be_bytes(caf[36..40].try_into().unwrap()) as usize;
            let prefix_bytes = 2 * 1536 * row;
            let (prefix, rest) = caf[68..].split_at(prefix_bytes);
            assert!(prefix.iter().all(|&b| b == 0));
            assert!(rest[..prefix_bytes].iter().any(|&b| b != 0));
        }
        if suffixes == ["pcm"] {
            let (prefix, rest) = concealed[0].split_at(2 * 1536 * 12 * 4);
            assert!(
                prefix
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&b| f32::from_le_bytes(b) == 0.0)
            );
            assert!(
                rest.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|&b| f32::from_le_bytes(b) != 0.0)
            );
        }
    }
    let output = dir.join("missing");
    let first = &a[..scene[0].1.len()];
    let refused = run(
        &["decode", "-", "--format", "damf", "-o", path(&output)],
        Some(first),
    );
    assert!(status(&refused, 2).contains("the first frame carries no JOC payload"));
    assert!(!output.with_extension("atmos").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn damage_after_the_first_unit_keeps_the_object_audio_and_events_aligned() {
    let dir = temp("first-unit-object-timing");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let scene = frames(&source);
    let mut clean = Vec::new();
    let mut damaged = Vec::new();
    for (i, (_, frame)) in scene.iter().cycle().take(94).enumerate() {
        clean.extend_from_slice(frame);
        let mut copy = frame.to_vec();
        if (1..64).contains(&i) {
            damage(&mut copy, false);
        }
        damaged.extend(copy);
    }
    let write = |bytes, code| {
        let base = dir.join("objects");
        status(
            &run(
                &["decode", "-", "--format", "damf", "-o", path(&base)],
                Some(bytes),
            ),
            code,
        );
        (
            std::fs::read(base.with_extension("atmos.audio")).unwrap(),
            std::fs::read_to_string(base.with_extension("atmos.metadata")).unwrap(),
        )
    };
    let (audio, metadata) = write(&damaged, 7);
    let (clean_audio, clean_metadata) = write(&clean, 0);
    let row = u32::from_be_bytes(audio[36..40].try_into().unwrap()) as usize;
    let samples = &audio[68..];
    let at = 64 * 1536;
    assert_eq!(audio.len(), clean_audio.len());
    assert_eq!(samples.len(), (94 * 1536 - 256) * row);
    // The first recovered block can overlap the decoder's last delayed block.
    assert!(
        samples[4 * 1536 * row..(at - 1536) * row]
            .iter()
            .all(|&b| b == 0)
    );
    assert!(
        samples[at * row..(at + 2 * 1536) * row]
            .iter()
            .any(|&b| b != 0)
    );
    let tail = 68 + (at + 2 * 1536) * row;
    assert!(audio[tail..].iter().any(|&b| b != 0));
    assert!(audio[tail..] == clean_audio[tail..]);
    let event_positions = |text: &str| {
        text.lines()
            .filter_map(|line| line.split_once("samplePos: "))
            .map(|(_, value)| value.trim().parse::<usize>().unwrap())
            .filter(|&position| position >= at)
            .collect::<Vec<_>>()
    };
    let positions = event_positions(&metadata);
    assert!(!positions.is_empty());
    assert_eq!(positions, event_positions(&clean_metadata));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_damaged_tail_after_the_first_unit_keeps_the_full_pcm_length() {
    let dir = temp("first-unit-pcm-timing");
    let source = std::fs::read(fixture(SCENE)).unwrap();
    let scene = frames(&source);
    let mut damaged = Vec::new();
    for (i, (_, frame)) in scene.iter().cycle().take(71).enumerate() {
        let mut copy = frame.to_vec();
        if i != 0 {
            damage(&mut copy, false);
        }
        damaged.extend(copy);
    }
    assert_eq!(pcm(&dir, &damaged, &[], 7).len(), 71 * 1536 * 6 * 4);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn decode_mode_keeps_legacy_audio_and_truehd_refuses_the_option() {
    let dir = temp("decode-mode");
    for (name, default_code) in [
        ("../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3", 7),
        ("../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3", 7),
    ] {
        let source = std::fs::read(fixture(name)).unwrap();
        let frames = frames(&source);
        let mut bad = source.clone();
        let first = frames[0].0.frame_bytes;
        damage(&mut bad[first..first + frames[1].0.frame_bytes], false);
        let clean = pcm(&dir, &source, &[], 0);
        assert_eq!(pcm(&dir, &bad, &["--on-crc-error", "decode"], 7), clean);
        // A pipe and a file use the same explicit policy.
        let pipe = run(
            &[
                "decode",
                "-",
                "--format",
                "pcm",
                "-o",
                "-",
                "--on-crc-error",
                "decode",
            ],
            Some(&bad),
        );
        status(&pipe, 7);
        assert_eq!(pipe.stdout, clean);
        let default = run(&["decode", "-", "--format", "pcm", "-o", "-"], Some(&bad));
        status(&default, default_code);
        if frames[0].0.syntax == oadec_eac3::Syntax::Ac3 {
            assert_eq!(default.stdout, clean);
        } else {
            assert_ne!(default.stdout, clean);
        }
    }
    let thd = fixture("tests/fixtures/authored-scene.mlp");
    let out = dir.join("truehd.pcm");
    let refused = run(
        &[
            "decode",
            path(&thd),
            "-o",
            path(&out),
            "--on-crc-error",
            "conceal",
        ],
        None,
    );
    assert!(status(&refused, 2).contains("--on-crc-error chooses what an E-AC-3 decode does"));
    assert!(!out.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every object output says the checksum of a dependent frame whose body does
/// not decode either, once and under either policy; a frame that only fails to
/// decode is not called a failed checksum.
#[test]
fn r18_p1b_object_outputs_count_the_checksum_of_an_undecodable_dependent() {
    let dir = temp("r18-p1b-objects");
    let source = std::fs::read(fixture("../oadec-eac3/tests/fixtures/joc-512-tones.ec3")).unwrap();
    let parts = frames(&source);
    let at: usize = parts[..11].iter().map(|(_, b)| b.len()).sum();
    let (header, dependent) = &parts[11];
    assert_eq!(header.stream_type, StreamType::Dependent);
    let base = dir.join("out");
    for (undecodable, failing) in [(true, true), (true, false), (false, true)] {
        let mut frame = dependent.to_vec();
        if undecodable {
            let end = frame.len() - 2;
            frame[end / 4..end].fill(0xff);
            oadec_eac3::repair::fix_crcs(&mut frame).unwrap();
        }
        if failing {
            damage(&mut frame, false);
        }
        let mut bytes = source.clone();
        bytes[at..at + frame.len()].copy_from_slice(&frame);
        for mode in [
            &["--format", "damf"][..],
            &["--format", "damf", "--metadata-only"],
            &["--format", "adm"],
            &["--format", "pcm", "--render", "5.1"],
        ] {
            for policy in ["decode", "conceal"] {
                let args = ["decode", "-", "--on-crc-error", policy, "-o", path(&base)];
                let said = status(&run(&[&args[..], mode].concat(), Some(&bytes)), 7);
                let what = format!("{undecodable}, {failing}, {mode:?}, {policy}\n{said}");
                let concealed = failing && policy == "conceal";
                for (words, want) in [
                    ("1 frames failed to decode", undecodable && !concealed),
                    ("1 CRC failures", failing),
                    ("1 E-AC-3 syncframes concealed", concealed),
                ] {
                    assert_eq!(said.contains(words), want, "{words}: {what}");
                }
                assert_eq!(said.contains("CRC failures"), failing, "{what}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
