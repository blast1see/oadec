//! A failed E-AC-3 checksum keeps its place in the programme while the
//! decoder disregards the frame body, including its object metadata.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::{FrameHeader, StreamType, frame::crc_ok};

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
        let damaged = |bad: &[u8]| [bad, good, bad, bad, good, bad].concat();
        let a = damaged(&a);
        let b = damaged(&b);
        let expected_len = (4 * blocks + 12) * 256 * 6 * 4;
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
        let start = i * 1536;
        let core = &stream_core[start * 24..(start + 1536) * 24];
        let full = &stream_concealed[start * 32..(start + 1536) * 32];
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
