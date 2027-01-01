//! End-to-end checks of the E-AC-3 delivery verdicts on the committed JOC
//! encode (`tests/fixtures/README.md`): what `verify` counts and what the
//! object decode exits with must agree, on the stream as encoded and on copies
//! of it rewritten in place.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oadec_eac3::FrameHeader;
use oadec_eac3::frame::{Frame, Noise, Options as FrameOptions};
use oadec_emdf::container::{self, PAYLOAD_ID_JOC};
use serde_json::Value;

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

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-eac3-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The exit code of `verify --json` and its report.
fn verify_json(path: &Path) -> (Option<i32>, Value) {
    let out = oadec(&["verify", "--json", path.to_str().unwrap()]);
    let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "verify --json of {} is not JSON ({e}): {}",
            path.display(),
            stderr(&out)
        )
    });
    (out.status.code(), report)
}

/// The object path counts a JOC payload whose declared size is wrong, as
/// `verify` and the PCM path always did. The committed encode carries none, so
/// neither `verify` nor the object decode may find one there.
#[test]
fn the_fixture_joc_payloads_declare_their_sizes_correctly() {
    let file = fixture("authored-scene.ec3");
    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["joc"]["parsed"], 63, "{report}");
    assert_eq!(report["joc"]["size_mismatches"], 0, "{report}");

    let dir = temp("size");
    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        dir.join("d").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Writes `n` bits of `value` at bit offset `at`, as `eac3-joc-config` does.
fn put_bits(buf: &mut [u8], at: usize, n: u32, value: u32) {
    for i in 0..n as usize {
        let bit = (value >> (n as usize - 1 - i)) & 1 == 1;
        let p = at + i;
        let mask = 1u8 << (7 - p % 8);
        if bit {
            buf[p / 8] |= mask;
        } else {
            buf[p / 8] &= !mask;
        }
    }
}

/// The frame check of clause 7.10, as `eac3-joc-config` computes it.
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x8005
            };
        }
    }
    crc
}

/// Rewrites a copy of an E-AC-3 stream frame by frame. `edit` names the fields
/// to write in one parsed frame as (bit offset in the frame, bits, value); the
/// frame check is repaired, so the copy differs from the encode in those fields
/// alone. Returns how many frames were changed.
fn rewrite_frames(
    bytes: &mut [u8],
    mut edit: impl FnMut(&Frame) -> Vec<(usize, u32, u32)>,
) -> usize {
    let mut noise = Noise::default();
    let mut pos = 0;
    let mut changed = 0;
    while pos < bytes.len() {
        let n = FrameHeader::parse(&bytes[pos..])
            .expect("a frame header")
            .frame_bytes;
        let opts = FrameOptions {
            dither: false,
            ..FrameOptions::default()
        };
        let parsed =
            Frame::parse(&bytes[pos..pos + n], &mut noise, opts).expect("the frame parses");
        let fields = edit(&parsed);
        let frame = &mut bytes[pos..pos + n];
        for &(at, bits, value) in &fields {
            put_bits(frame, at, bits, value);
        }
        if !fields.is_empty() {
            let crc = crc16(&frame[2..n - 2]);
            frame[n - 2..].copy_from_slice(&crc.to_be_bytes());
            changed += 1;
        }
        pos += n;
    }
    changed
}

/// The JOC payloads in a frame's skip fields, each with the bit offset of its
/// first byte from the start of the frame.
fn joc_payloads(frame: &Frame) -> Vec<(usize, container::Payload)> {
    let mut out = Vec::new();
    for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
        let mut i = 0;
        while i + 4 <= skip.len() {
            if skip[i] == 0x58
                && skip[i + 1] == 0x38
                && let Ok((c, used)) = container::parse_emdf_with_sync(&skip[i..])
            {
                for p in c.payloads.into_iter().filter(|p| p.id == PAYLOAD_ID_JOC) {
                    out.push((skip_bit + 8 * i + p.data_bit, p));
                }
                i += used.max(4);
                continue;
            }
            i += 1;
        }
    }
    out
}

/// Bit offsets, from the start of the frame, of the JOC payloads in a frame's
/// skip fields.
fn joc_payload_bits(frame: &Frame) -> Vec<usize> {
    joc_payloads(frame).into_iter().map(|(at, _)| at).collect()
}

/// The JOC measurement overrides were environment variables that changed the
/// decode without a word (`OADEC_JOC_LAG`, `OADEC_JOC_LOW`, `OADEC_JOC_PHASE`).
/// They are hidden flags now: a run with one says so on stderr and records it
/// in the loss report, and the environment no longer reaches the decode.
#[test]
fn a_joc_lag_override_is_announced_and_recorded() {
    let dir = temp("lag");
    let file = fixture("authored-scene.ec3");
    let default_lag = oadec_joc::LOW_DELAY - oadec_joc::MATRIX_ALIGN;
    let lag = (default_lag + 1).to_string();
    let run = |name: &str, flags: &[&str], env: Option<(&str, &str)>| {
        let report = dir.join(format!("{name}.json"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", file.to_str().unwrap(), "--format", "damf"])
            .args(flags)
            .arg("--loss-report")
            .arg(&report)
            .arg("-o")
            .arg(dir.join(name));
        if let Some((key, value)) = env {
            cmd.env(key, value);
        }
        let out = cmd.output().expect("run oadec");
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let audio = std::fs::read(dir.join(format!("{name}.atmos.audio"))).unwrap();
        let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        (stderr(&out), audio, report)
    };

    let (err, default_audio, report) = run("default", &[], None);
    assert!(!err.contains("measurement overrides"), "{err}");
    assert_eq!(report["overrides"], serde_json::json!([]), "{report}");

    let (err, audio, report) = run("lag", &["--joc-lag", &lag], None);
    assert!(
        err.contains(&format!(
            "measurement overrides: joc-lag {lag} (default {default_lag})"
        )),
        "{err}"
    );
    assert_eq!(report["overrides"][0]["flag"], "joc-lag", "{report}");
    assert_eq!(report["overrides"][0]["value"], default_lag + 1, "{report}");
    assert_eq!(report["overrides"][0]["default"], default_lag, "{report}");
    assert!(
        audio != default_audio,
        "--joc-lag did not reach the reconstruction"
    );

    let (err, audio, report) = run("env", &[], Some(("OADEC_JOC_LAG", lag.as_str())));
    assert!(!err.contains("measurement overrides"), "{err}");
    assert_eq!(report["overrides"], serde_json::json!([]), "{report}");
    assert!(
        audio == default_audio,
        "OADEC_JOC_LAG still changes the decode"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An operator as `--joc-low-fir` reads one: a tap a line, real part then
/// imaginary part, written so that reading it gives the same numbers back.
fn operator_file(path: &Path, taps: &[oadec_joc::Complex]) {
    let text: String = taps
        .iter()
        .map(|t| format!("{:?} {:?}\n", t.re, t.im))
        .collect();
    std::fs::write(path, text).unwrap();
}

/// `--joc-low-fir` puts an operator from a file where the measured one is, so
/// that the measured one can be measured again. Four files with a known
/// answer: the operator there is writes the objects the default writes; the
/// same with an empty tap either side writes them too, a slot later inside
/// the decoder and with the matrices held back to match; the plain turn
/// writes what `--flat-quadrature` writes; and all three are announced.
#[test]
fn a_joc_low_fir_override_is_announced_recorded_and_reaches_the_reconstruction() {
    let dir = temp("low-fir");
    let file = fixture("authored-scene.ec3");
    let run = |name: &str, flags: &[&str]| {
        let report = dir.join(format!("{name}.json"));
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", file.to_str().unwrap(), "--format", "damf"])
            .args(flags)
            .arg("--loss-report")
            .arg(&report)
            .arg("-o")
            .arg(dir.join(name))
            .output()
            .expect("run oadec");
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let audio = std::fs::read(dir.join(format!("{name}.atmos.audio"))).unwrap();
        let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        (stderr(&out), audio, report)
    };
    let (_, default_audio, _) = run("default", &[]);

    let usual = dir.join("usual.txt");
    let usual = usual.to_str().unwrap();
    operator_file(Path::new(usual), &oadec_joc::operator());
    let (err, audio, report) = run("usual", &["--joc-low-fir", usual]);
    assert!(
        err.contains(&format!(
            "measurement overrides: joc-low-fir {usual} (21 taps) \
             (default the 21 taps measured on the Dolby decoder)"
        )),
        "{err}"
    );
    assert_eq!(report["overrides"][0]["flag"], "joc-low-fir", "{report}");
    assert_eq!(
        report["overrides"][0]["value"],
        format!("{usual} (21 taps)"),
        "{report}"
    );
    assert!(
        audio == default_audio,
        "the operator there is, from a file, wrote other objects"
    );

    let mut taps = vec![oadec_joc::Complex::default()];
    taps.extend(oadec_joc::operator());
    taps.push(oadec_joc::Complex::default());
    let longer = dir.join("longer.txt");
    let longer = longer.to_str().unwrap();
    operator_file(Path::new(longer), &taps);
    let (err, audio, _) = run("longer", &["--joc-low-fir", longer]);
    assert!(err.contains("(23 taps)"), "{err}");
    assert!(
        audio == default_audio,
        "an empty tap either side of the operator wrote other objects"
    );
    // the matrices followed the longer hold by themselves: left where they
    // are for the operator there is, they meet the wrong samples
    let (err, audio, _) = run(
        "longer-unheld",
        &["--joc-low-fir", longer, "--joc-lag", "0"],
    );
    assert!(err.contains("joc-lag 0 (default 1)"), "{err}");
    assert!(
        audio != default_audio,
        "a longer hold without its lag wrote the same objects"
    );

    let mut taps = [oadec_joc::Complex::default(); oadec_joc::LOW_TAPS];
    taps[oadec_joc::LOW_DELAY] = oadec_joc::Complex { re: 0.0, im: -1.0 };
    let turn = dir.join("turn.txt");
    let turn = turn.to_str().unwrap();
    operator_file(Path::new(turn), &taps);
    let (_, audio, _) = run("turn", &["--joc-low-fir", turn]);
    let (_, flat, _) = run("flat", &["--flat-quadrature"]);
    assert!(
        flat != default_audio,
        "the fixture carries no phase shift, so it cannot show the operator"
    );
    assert!(
        audio == flat,
        "the plain turn from a file is not what --flat-quadrature writes"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What is not an operator is refused before anything is decoded, and so is
/// the operator beside a flag that would put the lowest subband through
/// something else.
#[test]
fn a_joc_low_fir_that_cannot_be_applied_is_refused() {
    let dir = temp("low-fir-refused");
    let file = fixture("authored-scene.ec3");
    let target = dir.join("refused");
    let decode = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", file.to_str().unwrap(), "--format", "damf"])
            .args(flags)
            .arg("-o")
            .arg(&target)
            .output()
            .expect("run oadec");
        assert!(
            !dir.join("refused.atmos.audio").exists(),
            "{flags:?} was refused and still wrote"
        );
        (out.status.code(), stderr(&out))
    };

    let short = dir.join("short.txt");
    let short = short.to_str().unwrap();
    operator_file(
        Path::new(short),
        &[oadec_joc::Complex::default(); oadec_joc::LOW_TAPS - 2],
    );
    let (code, said) = decode(&["--joc-low-fir", short]);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("19 taps: an operator has an odd number of them, 21 or more"),
        "{said}"
    );

    let words = dir.join("words.txt");
    let words = words.to_str().unwrap();
    std::fs::write(words, "0.5 -0.5\nhalf a turn\n").unwrap();
    let (code, said) = decode(&["--joc-low-fir", words]);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("line 2 is not a real part and an imaginary part: \"half a turn\""),
        "{said}"
    );

    let missing = dir.join("missing.txt");
    let (code, said) = decode(&["--joc-low-fir", missing.to_str().unwrap()]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("cannot read "), "{said}");

    let usual = dir.join("usual.txt");
    let usual = usual.to_str().unwrap();
    operator_file(Path::new(usual), &oadec_joc::operator());
    for other in [
        &["--flat-quadrature"][..],
        &["--joc-low-band", "untouched"][..],
    ] {
        let mut flags = vec!["--joc-low-fir", usual];
        flags.extend(other);
        let (code, said) = decode(&flags);
        assert_eq!(code, Some(2), "{other:?}: {said}");
        assert!(said.contains("cannot be used with"), "{other:?}: {said}");
    }

    // and it measures the JOC decode alone: samples have no lowest subband
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", file.to_str().unwrap(), "--format", "wav"])
        .args(["--joc-low-fir", usual, "-o"])
        .arg(dir.join("samples.wav"))
        .output()
        .expect("run oadec");
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains("--joc-lag, --joc-low-band, --joc-low-fir and --joc-phase measure"),
        "{said}"
    );
    assert!(!dir.join("samples.wav").exists(), "refused and still wrote");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The committed encode looks like every JOC stream measured: its OAMD and JOC
/// payload configurations meet table 56 of TS 103 420 as far as it is enforced,
/// and its `complexity_index_type_a` is the OAMD object total of clause 8.3,
/// 16 (an LFE bed and fifteen dynamic objects).
#[test]
fn the_fixture_meets_table_56_and_clause_8_3() {
    let (code, report) = verify_json(&fixture("authored-scene.ec3"));
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["clean"], true, "{report}");
    assert_eq!(report["joc_extension"]["flag"], true, "{report}");
    assert_eq!(report["joc_extension"]["complexity_index"], 16, "{report}");
    assert_eq!(
        report["failures"]["payload_config_violations"], 0,
        "{report}"
    );
    assert_eq!(report["failures"]["complexity_mismatches"], 0, "{report}");
}

/// A JOC payload configured outside table 56 is non-conformant for `verify`,
/// and only for `verify`: the configuration changes neither the audio nor the
/// metadata, so the object decode of the same copy stays clean.
#[test]
fn a_payload_configuration_outside_table_56_is_non_conformant() {
    let dir = temp("table56");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    // `priority` (5 bits) and `proc_allowed` (2 bits) end the configuration,
    // right in front of the variable_bits(8) payload size
    let changed = rewrite_frames(&mut bytes, |frame| {
        joc_payloads(frame)
            .into_iter()
            .map(|(at, p)| {
                assert_eq!(
                    (p.config.priority, p.config.proc_allowed),
                    (Some(0), Some(0))
                );
                let size_bits = if p.data.len() < 256 { 9 } else { 18 };
                (at - size_bits - 7, 5, 3)
            })
            .collect()
    });
    assert_eq!(changed, 63);
    let file = dir.join("priority.ec3");
    std::fs::write(&file, &bytes).unwrap();

    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "{report}");
    assert_eq!(report["failures"]["crc_failures"], 0, "{report}");
    assert_eq!(report["joc"]["parsed"], 63, "{report}");
    assert_eq!(
        report["failures"]["payload_config_violations"], 63,
        "{report}"
    );
    assert_eq!(
        report["first_error"], "frame 0: payload 14: priority is not 0, Table 56 requires 0",
        "{report}"
    );
    metadata_commands_follow_verify(&file);

    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        dir.join("d").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `complexity_index_type_a` shall equal the total of bed, ISF and dynamic
/// objects the OAMD declares (TS 103 420 clause 8.3.2.2). The encode with the
/// index set to 15 in every frame is non-conformant for `verify`; the object
/// decode does not read the index and stays clean.
#[test]
fn a_complexity_index_that_disagrees_with_the_oamd_is_non_conformant() {
    let dir = temp("complexity");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let changed = rewrite_frames(&mut bytes, |frame| {
        let bsi = &frame.bsi;
        assert_eq!(bsi.joc_extension(), Some((true, 16)));
        // addbsi closes the bsi, and complexity_index_type_a is its second byte
        vec![(bsi.end_bit - 8 * (bsi.addbsi.len() - 1), 8, 15)]
    });
    assert_eq!(changed, 63);
    let file = dir.join("complexity.ec3");
    std::fs::write(&file, &bytes).unwrap();

    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "{report}");
    assert_eq!(report["failures"]["crc_failures"], 0, "{report}");
    assert_eq!(report["joc_extension"]["complexity_index"], 15, "{report}");
    assert_eq!(report["failures"]["complexity_mismatches"], 63, "{report}");
    assert_eq!(
        report["first_error"],
        "frame 0: complexity_index_type_a 15 differs from the OAMD object total 16 (clause 8.3)",
        "{report}"
    );
    metadata_commands_follow_verify(&file);

    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        dir.join("d").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `joc_ext_config_idx` 1 to 7 are reserved (TS 103 420 table 49), so such a
/// payload cannot be read to its end. The object path held the previous
/// matrices and counted the payload among the metadata errors without saying
/// which; `verify` counted it as a parse error. A copy of the encode with the
/// field set to 5 in all 63 payloads, and nothing else changed, has to fail
/// both with the field named, and the object decode still holds the matrices.
#[test]
fn a_reserved_joc_extension_is_named_and_the_matrices_held() {
    let dir = temp("ext");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    // the field follows the 3-bit downmix configuration and the 6-bit object count
    let changed = rewrite_frames(&mut bytes, |frame| {
        joc_payload_bits(frame)
            .into_iter()
            .map(|at| (at + 9, 3, 5))
            .collect()
    });
    assert_eq!(
        changed, 63,
        "every frame of the fixture carries a JOC payload"
    );
    let file = dir.join("reserved-ext.ec3");
    std::fs::write(&file, &bytes).unwrap();

    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "{report}");
    assert_eq!(report["clean"], false, "{report}");
    assert_eq!(
        report["failures"]["crc_failures"], 0,
        "the rewrite broke a frame check: {report}"
    );
    assert_eq!(report["joc"]["reserved_ext_config"], 63, "{report}");
    assert_eq!(
        report["joc"]["errors"], 0,
        "a reserved extension is counted on its own: {report}"
    );
    metadata_commands_follow_verify(&file);

    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        dir.join("d").to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert!(
        err.contains(
            "first problem: frame 0: joc_ext_config_idx 5 is reserved; matrices held from the previous frame"
        ),
        "{err}"
    );
    assert!(
        err.contains("63 JOC payloads with a reserved joc_ext_config_idx"),
        "{err}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A decode of an E-AC-3 file that holds no whole syncframe has nothing to
/// deliver, and says so with exit 2 whatever the format, as a TrueHD decode
/// does. The first 100 bytes of the encode open with a sync word, so the file
/// takes the E-AC-3 path; the WAVE and PCM outputs exited 7 over the skipped
/// bytes and left an empty output file behind.
#[test]
fn a_file_without_a_whole_syncframe_is_refused_by_every_decode_format() {
    let dir = temp("no-syncframe");
    let bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let input = dir.join("truncated.ec3");
    std::fs::write(&input, &bytes[..100]).unwrap();
    for format in ["wav", "pcm", "damf", "adm"] {
        let out = dir.join(format!("out-{format}"));
        let run = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--format",
            format,
            "-o",
            out.to_str().unwrap(),
        ]);
        assert_eq!(
            run.status.code(),
            Some(2),
            "--format {format}: {}",
            stderr(&run)
        );
        assert!(
            !stderr(&run).trim().is_empty(),
            "--format {format} exited 2 without a word"
        );
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("out-"))
            .collect();
        assert!(left.is_empty(), "--format {format} left {left:?} behind");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bit offset, from the start of the frame, of the 16-bit length word of
/// every EMDF container in a frame's skip fields that opens.
fn container_length_bits(frame: &Frame) -> Vec<usize> {
    let mut out = Vec::new();
    for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
        let mut i = 0;
        while i + 4 <= skip.len() {
            if skip[i] == 0x58
                && skip[i + 1] == 0x38
                && let Ok((_, used)) = container::parse_emdf_with_sync(&skip[i..])
            {
                out.push(skip_bit + 8 * (i + 2));
                i += used.max(4);
                continue;
            }
            i += 1;
        }
    }
    out
}

/// The exit code and the `--json` report of a metadata command.
fn metadata_json(command: &str, path: &Path) -> (Option<i32>, Value) {
    let out = oadec(&[command, "--json", path.to_str().unwrap()]);
    let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{command} --json of {} is not JSON ({e}): {}",
            path.display(),
            stderr(&out)
        )
    });
    (out.status.code(), report)
}

/// `emdf` and `oamd` decide with the checks `verify` makes. Their own walk reads
/// the framing and the containers; a fault only `verify` looked at, in a JOC
/// payload, the payload configuration or the complexity index, left them clean
/// on a copy `verify` calls non-conformant. Both carry the verdict of `verify`
/// in their report now, exit as it exits, and name what it found first.
fn metadata_commands_follow_verify(file: &Path) {
    let (code, report) = verify_json(file);
    for command in ["emdf", "oamd"] {
        let (own, r) = metadata_json(command, file);
        assert_eq!(own, code, "{command}: {r}");
        assert_eq!(r["clean"], report["clean"], "{command}: {r}");
        assert_eq!(r["verify"]["clean"], report["clean"], "{command}: {r}");
        assert_eq!(
            r["verify"]["first_problem"], report["first_error"],
            "{command}: {r}"
        );
    }
}

/// `oamd` walks the containers `emdf` walks, and it reported an incomplete
/// walk as clean: a container that does not open was skipped without a word,
/// and the sync errors and unparsed frames of the walk were dropped. Both
/// commands now judge the same walk. On a copy of the encode with one container
/// too long for the frame, and on one with three bytes of noise between two frames, they
/// agree: exit 7, and the same counts.
#[test]
fn oamd_and_emdf_judge_the_same_unread_metadata() {
    let dir = temp("unread");
    let original = std::fs::read(fixture("authored-scene.ec3")).unwrap();

    // the first container of frame 10 declares a length of 65 535 bytes, more than the frame holds
    let mut cut = original.clone();
    let mut index = 0;
    let changed = rewrite_frames(&mut cut, |frame| {
        index += 1;
        if index != 11 {
            return Vec::new();
        }
        let at = container_length_bits(frame);
        assert!(!at.is_empty(), "frame 10 carries a container");
        vec![(at[0], 16, 0xFFFF)]
    });
    assert_eq!(changed, 1);
    let cut_path = dir.join("container.ec3");
    std::fs::write(&cut_path, &cut).unwrap();

    // three bytes of noise between frames 20 and 21
    let frame_bytes = FrameHeader::parse(&original).unwrap().frame_bytes;
    let mut noisy = original[..20 * frame_bytes].to_vec();
    noisy.extend_from_slice(&[0x00, 0x11, 0x22]);
    noisy.extend_from_slice(&original[20 * frame_bytes..]);
    let noisy_path = dir.join("sync.ec3");
    std::fs::write(&noisy_path, &noisy).unwrap();

    for (path, what) in [(&cut_path, "container"), (&noisy_path, "sync")] {
        let (emdf_code, emdf) = metadata_json("emdf", path);
        let (oamd_code, oamd) = metadata_json("oamd", path);
        assert_eq!(emdf_code, Some(7), "{what}: emdf {emdf}");
        assert_eq!(oamd_code, Some(7), "{what}: oamd {oamd}");
        assert_eq!(oamd["clean"], false, "{what}: {oamd}");
        for key in ["sync_errors", "container_errors"] {
            assert_eq!(
                oamd[key], emdf[key],
                "{what}: {key}: oamd {oamd} emdf {emdf}"
            );
        }
        assert_eq!(oamd["unparsed_units"], emdf["unparsed_frames"], "{what}");
        assert!(oamd["first_error"].is_string(), "{what}: {oamd}");
    }
    let (_, container) = metadata_json("oamd", &cut_path);
    assert!(
        container["container_errors"].as_u64().unwrap() >= 1,
        "{container}"
    );
    assert!(container["payloads"].as_u64().unwrap() < 63, "{container}");
    let (_, sync) = metadata_json("oamd", &noisy_path);
    assert!(sync["sync_errors"].as_u64().unwrap() >= 1, "{sync}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bit offset, from the start of the frame, of the 16-bit length word of
/// every EMDF container in a frame's skip fields that opens, and the length it
/// declares.
fn container_lengths(frame: &Frame) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
        let mut i = 0;
        while i + 4 <= skip.len() {
            if skip[i] == 0x58
                && skip[i + 1] == 0x38
                && let Ok((_, used)) = container::parse_emdf_with_sync(&skip[i..])
            {
                out.push((skip_bit + 8 * (i + 2), used));
                i += used.max(4);
                continue;
            }
            i += 1;
        }
    }
    out
}

/// Every command on a copy of the fixture whose frame 10 has lost its EMDF
/// container: `verify`, `emdf` and `oamd` call the copy non-conformant with
/// exactly that frame counted, the object decode holds the matrices of the frame
/// before and names the frame, and the PCM decode exits 7.
fn every_command_fails_on_frame_10(file: &Path, dir: &Path) {
    every_command_fails_on_frame_10_as(file, dir, "no EMDF container in the skip fields");
}

/// [`every_command_fails_on_frame_10`], with what `verify` names as the
/// first problem of frame 10.
fn every_command_fails_on_frame_10_as(file: &Path, dir: &Path, first: &str) {
    let (code, report) = verify_json(file);
    assert_eq!(code, Some(7), "verify: {report}");
    assert_eq!(
        report["first_error"],
        format!("frame 10: {first}"),
        "{report}"
    );
    for command in ["emdf", "oamd"] {
        let (code, report) = metadata_json(command, file);
        assert_eq!(code, Some(7), "{command}: {report}");
        assert_eq!(report["container_errors"], 1, "{command}: {report}");
    }
    let damf = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        dir.join("d").to_str().unwrap(),
    ]);
    let err = stderr(&damf);
    assert_eq!(damf.status.code(), Some(7), "decode --format damf: {err}");
    assert!(
        err.contains("frame 10: no EMDF container"),
        "the decode names the frame: {err}"
    );
    let pcm = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "pcm",
        "-o",
        dir.join("p.f32").to_str().unwrap(),
    ]);
    assert_eq!(
        pcm.status.code(),
        Some(7),
        "decode --format pcm: {}",
        stderr(&pcm)
    );
}

/// Writes to `dir` a copy of the fixture whose frame 10 container is rewritten by
/// `edit`, which is given the bit offset of the container's length word and the
/// length it declares and returns the field to write.
fn with_frame_10_container(
    dir: &Path,
    name: &str,
    edit: impl Fn(usize, usize) -> (usize, u32, u32),
) -> PathBuf {
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let mut index = 0;
    let changed = rewrite_frames(&mut bytes, |frame| {
        index += 1;
        if index != 11 {
            return Vec::new();
        }
        let lengths = container_lengths(frame);
        assert_eq!(lengths.len(), 1, "frame 10 carries one container");
        let (at, declared) = lengths[0];
        vec![edit(at, declared)]
    });
    assert_eq!(changed, 1);
    let file = dir.join(name);
    std::fs::write(&file, &bytes).unwrap();
    file
}

/// A container declaring one byte fewer than its syntax takes opened as if the
/// length were right, and every command called the copy clean. The length is
/// held to the syntax now. `verify` had counted such a frame and named it as the
/// first problem, and still called the file clean.
///
/// Since round 7 a container is read from the bytes its length declares and no
/// further (decision K12). The last byte of the fixture's container is its
/// secondary protection word, so one byte fewer ends inside that word, its four
/// payloads whole: `verify` names it `emdf.protection_truncated`, not a
/// missing container. Every command still fails on frame 10, and the payloads
/// are not used.
#[test]
fn a_container_whose_declared_length_disagrees_with_its_syntax_does_not_open() {
    let dir = temp("length");
    let file = with_frame_10_container(&dir, "short.ec3", |at, declared| {
        (at, 16, declared as u32 - 1)
    });
    every_command_fails_on_frame_10_as(
        &file,
        &dir,
        "container cut inside its protection block, its payloads whole (4)",
    );
    let (_, report) = verify_json(&file);
    assert_eq!(fired(&report, "emdf.protection_truncated")["count"], 1);
    assert_eq!(report["failures"]["missing_containers"], 0, "{report}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A frame whose container is gone, its sync word erased and its skip fields
/// left the length they were, has lost its metadata as surely as one whose
/// container is broken. `verify` and both decodes counted it; `emdf` and `oamd`
/// found no sync word, reported nothing for the frame and exited clean.
#[test]
fn a_frame_whose_container_is_erased_is_a_fault_for_every_command() {
    let dir = temp("erased");
    let file = with_frame_10_container(&dir, "erased.ec3", |at, _| (at - 16, 16, 0));
    every_command_fails_on_frame_10(&file, &dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A frame whose CRC fails is a fault `verify` counts, while `emdf` and `oamd`
/// parsed the same frame for its metadata and never looked at the check. The
/// copy flips one bit of the CRC word of frame 10 and nothing else, so the
/// frame still parses and its container still opens.
#[test]
fn a_frame_whose_crc_fails_is_non_conformant_for_the_metadata_commands() {
    let dir = temp("crc");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let frame_bytes = FrameHeader::parse(&bytes).unwrap().frame_bytes;
    bytes[11 * frame_bytes - 1] ^= 0x01;
    let file = dir.join("crc.ec3");
    std::fs::write(&file, &bytes).unwrap();

    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "verify: {report}");
    assert_eq!(report["failures"]["crc_failures"], 1, "{report}");
    for command in ["emdf", "oamd"] {
        let (code, report) = metadata_json(command, &file);
        assert_eq!(code, Some(7), "{command}: {report}");
        assert_eq!(report["crc_failures"], 1, "{command}: {report}");
        assert_eq!(report["container_errors"], 0, "{command}: {report}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A JOC payload whose object count no longer fits the rest of it cannot be read
/// to its end, which `verify` counts. `emdf` and `oamd` read the Object Audio
/// Metadata beside it and called the copy clean. The copy changes the object
/// count of the JOC payload of frame 10 alone and repairs the frame check.
#[test]
fn a_joc_payload_that_cannot_be_read_fails_the_metadata_commands_as_it_fails_verify() {
    let dir = temp("joc-objects");
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let mut index = 0;
    // the 6-bit object count follows the 3-bit downmix configuration
    let changed = rewrite_frames(&mut bytes, |frame| {
        index += 1;
        if index != 11 {
            return Vec::new();
        }
        joc_payload_bits(frame)
            .into_iter()
            .map(|at| (at + 3, 6, 15))
            .collect()
    });
    assert_eq!(changed, 1);
    let file = dir.join("joc-objects.ec3");
    std::fs::write(&file, &bytes).unwrap();

    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "{report}");
    assert_eq!(report["failures"]["crc_failures"], 0, "{report}");
    assert!(
        report["first_error"]
            .as_str()
            .is_some_and(|e| e.starts_with("frame 10: JOC")),
        "{report}"
    );
    metadata_commands_follow_verify(&file);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A substream in which every container is broken read like one that carries no
/// EMDF at all. A frame whose skip fields hold no container that opens counts
/// only where containers do open, because skip fields may carry anything else:
/// two AC-3 clips of the work directory fill them in some 1 100 frames, and so
/// does the AC-3 core of a configuration 4 stream. The JOC extension declared in
/// the `addbsi` of a frame is the other evidence that its substream carries
/// EMDF, since that extension rides in an EMDF container (TS 103 420 clause
/// 8.3.1), and the fixture declares it in all 63 frames. Both copies below break
/// every container, one by the declared length and one by erasing the sync word,
/// and every command called them clean.
#[test]
fn a_substream_whose_containers_are_all_broken_is_still_a_fault() {
    for (tag, erase) in [("length", false), ("sync", true)] {
        let dir = temp(&format!("all-{tag}"));
        let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
        let changed = rewrite_frames(&mut bytes, |frame| {
            container_lengths(frame)
                .into_iter()
                .map(|(at, declared)| {
                    if erase {
                        (at - 16, 16, 0)
                    } else {
                        (at, 16, declared as u32 - 1)
                    }
                })
                .collect()
        });
        assert_eq!(changed, 63, "{tag}: every frame of the fixture carries one");
        let file = dir.join(format!("all-{tag}.ec3"));
        std::fs::write(&file, &bytes).unwrap();

        let (code, report) = verify_json(&file);
        assert_eq!(code, Some(7), "{tag} verify: {report}");
        for command in ["emdf", "oamd"] {
            let (code, r) = metadata_json(command, &file);
            assert_eq!(code, Some(7), "{tag} {command}: {r}");
            assert_eq!(r["clean"], false, "{tag} {command}: {r}");
            assert_eq!(r["container_errors"], 63, "{tag} {command}: {r}");
        }
        let pcm = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "--format",
            "pcm",
            "-o",
            dir.join("p.f32").to_str().unwrap(),
        ]);
        assert_eq!(
            pcm.status.code(),
            Some(7),
            "{tag} decode --format pcm: {}",
            stderr(&pcm)
        );
        // the object decode has nothing to start from and refuses the copy,
        // which is exit 2 and not a verdict on the stream
        let damf = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "--format",
            "damf",
            "-o",
            dir.join("d").to_str().unwrap(),
        ]);
        assert_eq!(
            damf.status.code(),
            Some(2),
            "{tag} decode --format damf: {}",
            stderr(&damf)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A clean E-AC-3 decode says it is done, to samples and to objects alike.
///
/// The E-AC-3 paths have their own decoders and never said it; the word was
/// printed by the TrueHD PCM path alone.
#[test]
fn a_clean_eac3_decode_says_it_is_done() {
    let dir = temp("done-eac3");
    let stream = fixture("authored-scene.ec3");
    for format in ["pcm", "damf"] {
        let target = dir.join(format!("out-{format}"));
        let out = oadec(&[
            "decode",
            stream.to_str().unwrap(),
            "--format",
            format,
            "-o",
            target.to_str().unwrap(),
        ]);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(0), "{format}: {said}");
        assert!(
            said.lines().last().is_some_and(|l| l.trim() == "done"),
            "a clean E-AC-3 {format} decode must end by saying so: {said:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Where each syncframe of `stream` begins.
fn frame_offsets(stream: &[u8]) -> Vec<usize> {
    let mut at = 0;
    let mut out = Vec::new();
    while at + 8 <= stream.len() {
        let header = FrameHeader::parse(&stream[at..]).expect("a syncframe");
        out.push(at);
        at += header.frame_bytes;
    }
    out
}

/// The rule of `id` in the `diagnostics` of a report, which has to be there.
fn fired<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["diagnostics"]["rules"]
        .as_array()
        .expect("the rules that fired")
        .iter()
        .find(|rule| rule["id"] == id)
        .unwrap_or_else(|| panic!("{id} did not fire: {}", report["diagnostics"]))
}

/// A rule and its counter are one fact told twice, and the report tells it
/// twice: every rule that fired is counted under its counter as often as it
/// fired, and every counter that is not zero has its rule.
fn the_rules_are_the_counters(report: &Value) {
    let rules = report["diagnostics"]["rules"].as_array().unwrap();
    for rule in rules {
        // a rule that came with its name is counted nowhere but in itself
        let Some(counter) = rule["legacy_counter"].as_str() else {
            continue;
        };
        assert_eq!(
            report["failures"][counter], rule["magnitude"],
            "{}: {}",
            rule["id"], report["failures"]
        );
    }
    for (counter, count) in report["failures"].as_object().unwrap() {
        if count.as_u64() != Some(0) {
            assert!(
                rules
                    .iter()
                    .any(|rule| rule["legacy_counter"] == counter.as_str()),
                "{counter} counts {count} and no rule fired"
            );
        }
    }
}

/// The findings of a pass over an AC-3 family stream name the rule, say
/// where, and say whether a decode fails on it; a stream nothing is found in
/// has none, and its report is the report it was.
#[test]
fn a_finding_names_its_rule_and_its_frame() {
    let dir = temp("findings");
    let clean = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let offsets = frame_offsets(&clean);

    // nothing found: no rule, no worst severity, and no block in the text
    let (code, report) = verify_json(&fixture("authored-scene.ec3"));
    assert_eq!(code, Some(0));
    let d = &report["diagnostics"];
    assert_eq!(d["schema"], 1);
    assert_eq!(d["rules"], serde_json::json!([]), "{d}");
    assert_eq!(d["findings"], serde_json::json!([]));
    assert!(d["worst"].is_null() && d["fail_on"] == "error");
    the_rules_are_the_counters(&report);
    let text = oadec(&["verify", fixture("authored-scene.ec3").to_str().unwrap()]);
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        !said.contains("Findings:") && !said.contains("Rules:"),
        "{said}"
    );

    // a bit in the middle of frame 10 changed: the frame will not decode,
    // and the finding is where the syncframe is
    let mut broken = clean.clone();
    broken[offsets[10] + 200] ^= 0x10;
    let file = dir.join("decode.ec3");
    std::fs::write(&file, &broken).unwrap();
    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7));
    let rule = fired(&report, "frame.decode");
    assert_eq!(rule["first"]["offset"], offsets[10], "{rule}");
    assert_eq!(rule["delivery"], true);
    the_rules_are_the_counters(&report);

    // a bit of the CRC word of frame 10 changed: the CRC of that frame, at
    // that frame
    let mut crc = clean.clone();
    crc[offsets[11] - 1] ^= 0x10;
    let file = dir.join("crc.ec3");
    std::fs::write(&file, &crc).unwrap();
    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7));
    let rule = fired(&report, "frame.crc");
    assert_eq!(rule["severity"], "error");
    assert_eq!(rule["delivery"], true);
    assert_eq!(rule["count"], 1);
    assert_eq!(rule["first"]["frame"], 10, "{rule}");
    // six blocks of 256 samples at 48 kHz
    let seconds = rule["first"]["seconds"].as_f64().unwrap();
    assert!((seconds - 10.0 * 0.032).abs() < 1e-9, "{seconds}");
    assert_eq!(rule["first_message"], "CRC failure");
    assert_eq!(report["diagnostics"]["worst"], "error");
    assert!(
        report["diagnostics"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule"] == "frame.crc" && f["frame"] == 10)
    );
    the_rules_are_the_counters(&report);
    let text = oadec(&["verify", file.to_str().unwrap()]);
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        said.lines().any(|l| l.starts_with("Findings:")
            && l.contains("frame.crc")
            && l.contains("frame 10")
            && l.contains("CRC failure")),
        "{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.starts_with("Rules:") && l.contains("(fail on error)")),
        "{said}"
    );
    // the report still closes as it did
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[lines.len() - 1].starts_with("Result:")
            && lines[lines.len() - 2].starts_with("Speed:")
    );

    // Five bytes that are no syncframe in front of frame 3. The walk takes a
    // frame only when a sync word follows it, so frame 2 goes with them: the
    // sync error is where frame 2 begins, and what is skipped is that frame
    // and the five bytes.
    let mut gap = clean[..offsets[3]].to_vec();
    gap.extend_from_slice(&[0xFF; 5]);
    gap.extend_from_slice(&clean[offsets[3]..]);
    let file = dir.join("gap.ec3");
    std::fs::write(&file, &gap).unwrap();
    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7));
    let skipped = fired(&report, "frame.skipped");
    assert_eq!(
        skipped["magnitude"],
        offsets[3] - offsets[2] + 5,
        "{skipped}"
    );
    assert_eq!(skipped["first"]["offset"], offsets[2]);
    assert!(skipped["first"]["frame"].is_null());
    // two sync errors: no sync word after frame 2, and the search from there
    let sync = fired(&report, "frame.sync");
    assert_eq!(sync["count"], 2, "{sync}");
    assert_eq!(sync["first"]["offset"], offsets[2]);
    assert_eq!(sync["last"]["offset"], offsets[2] + 1);
    the_rules_are_the_counters(&report);

    // what verify counts and a decode does not says so, rule by rule
    let found = |name: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("found")
            .join(name)
    };
    let (code, report) = verify_json(&found("eac3-complexity-index-mismatch.bin"));
    assert_eq!(code, Some(7));
    let rule = fired(&report, "bsi.complexity_index");
    assert_eq!(rule["delivery"], false, "{rule}");
    assert!(
        report["diagnostics"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["delivery"] == false),
        "{}",
        report["diagnostics"]
    );
    the_rules_are_the_counters(&report);
    let (code, report) = verify_json(&found("eac3-payload-without-object-element.bin"));
    assert_eq!(code, Some(7));
    let rule = fired(&report, "oamd.unusable");
    assert_eq!(rule["delivery"], true);
    assert_eq!(rule["first"]["frame"], 1, "{rule}");
    the_rules_are_the_counters(&report);

    std::fs::remove_dir_all(&dir).ok();
}

/// `--max-per-rule` changes how many findings of a rule are listed in full,
/// and no count: five frames whose CRC fails are five findings whatever is
/// listed of them.
#[test]
fn the_listing_limit_changes_what_is_listed_and_no_count() {
    let dir = temp("listing");
    let mut stream = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let offsets = frame_offsets(&stream);
    for frame in [4, 9, 14, 19, 24] {
        stream[offsets[frame + 1] - 1] ^= 0x10;
    }
    let file = dir.join("five.ec3");
    std::fs::write(&file, &stream).unwrap();
    let path = file.to_str().unwrap();
    let report = |args: &[&str]| -> Value {
        let mut all = vec!["verify", "--json"];
        all.extend_from_slice(args);
        all.push(path);
        let out = oadec(&all);
        assert_eq!(out.status.code(), Some(7), "{args:?}");
        serde_json::from_slice(&out.stdout).expect("JSON")
    };
    for (args, listed) in [
        (&[][..], 5),
        (&["--max-per-rule", "2"][..], 2),
        (&["--max-per-rule", "0"][..], 5),
        (&["--max-per-rule", "1"][..], 1),
    ] {
        let report = report(args);
        let rule = fired(&report, "frame.crc");
        assert_eq!(rule["count"], 5, "{args:?}");
        assert_eq!(rule["listed"], listed, "{args:?}");
        assert_eq!(rule["suppressed"], 5 - listed, "{args:?}");
        assert_eq!(
            (&rule["first"]["frame"], &rule["last"]["frame"]),
            (&4.into(), &24.into())
        );
        let findings = report["diagnostics"]["findings"].as_array().unwrap();
        assert_eq!(
            findings.iter().filter(|f| f["rule"] == "frame.crc").count(),
            listed as usize,
            "{args:?}"
        );
        assert_eq!(report["failures"]["crc_failures"], 5);
        the_rules_are_the_counters(&report);
    }
    assert_eq!(report(&[])["diagnostics"]["max_per_rule"], 20);
    assert_eq!(
        report(&["--max-per-rule", "2"])["diagnostics"]["max_per_rule"],
        2
    );
    let text = oadec(&["verify", "--max-per-rule", "2", path]);
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        said.contains("frame.crc: 2 listed, 3 more not listed (--max-per-rule), last at frame 24"),
        "{said}"
    );
    // two findings of the rule in full, whatever else of the report says CRC
    assert_eq!(
        said.lines()
            .filter(|l| l.contains(" frame.crc ") && l.ends_with("CRC failure"))
            .count(),
        2,
        "{said}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// An option that is about a TrueHD stream, or about the object decode, is
/// refused where it has nothing to act on. A stream of the AC-3 family has
/// one programme and no presentations, and no access units flagged as
/// duplicates; and a reading of the JOC matrices reaches nothing when the
/// samples of the downmix are what is written. What does apply is taken,
/// each beside the refusal it is nearest to.
#[test]
fn an_option_with_nothing_to_act_on_is_refused_on_eac3() {
    let dir = temp("nothing-to-act-on");
    let ec3 = fixture("authored-scene.ec3");
    let ec3 = ec3.to_str().unwrap();
    let target = dir.join("out");
    let run = |format: &str, options: &[&str]| {
        let mut args = vec!["decode", ec3, "--format", format];
        args.extend(options);
        args.extend(["-o", target.to_str().unwrap()]);
        oadec(&args)
    };
    let refused = |format: &str, options: &[&str], says: &str| {
        let out = run(format, options);
        let said = stderr(&out);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{options:?} --format {format}: {said}"
        );
        assert!(said.contains(says), "{options:?} --format {format}: {said}");
    };
    let taken = |format: &str, options: &[&str]| {
        let out = run(format, options);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{options:?} --format {format}: {}",
            stderr(&out)
        );
    };

    for format in ["pcm", "wav"] {
        for presentation in ["0", "2", "3"] {
            refused(
                format,
                &["-p", presentation],
                "--presentation names one of the presentations of a TrueHD stream",
            );
        }
        for reading in [
            "--no-clip-gain",
            "--flat-quadrature",
            "--sparse-as-printed",
            "--steep-as-printed",
        ] {
            refused(format, &[reading], "are about the JOC object decode");
        }
    }
    for format in ["pcm", "wav", "damf", "adm"] {
        refused(
            format,
            &["--keep-duplicates"],
            "it does not apply to an AC-3 or E-AC-3 stream",
        );
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "a refusal wrote {left:?}");

    // the same options where they have something to act on
    taken("pcm", &["--core-only"]);
    taken("pcm", &["--no-dither", "--no-tpnp", "--ecpl-spec"]);
    taken("damf", &["--no-clip-gain"]);
    taken("damf", &["--steep-as-printed", "--sparse-as-printed"]);
    taken("damf", &["-p", "3"]);
    std::fs::remove_dir_all(&dir).ok();
}

/// `compare` on a stream of the AC-3 family refuses a presentation, the
/// integer format of a TrueHD reference and kept duplicates: its reference is
/// 32-bit float, and it has one programme.
#[test]
fn compare_refuses_an_option_of_a_truehd_comparison_on_eac3() {
    let dir = temp("compare-nothing-to-act-on");
    let ec3 = fixture("authored-scene.ec3");
    let ec3 = ec3.to_str().unwrap();
    let reference = dir.join("ours.f32");
    let decoded = oadec(&[
        "decode",
        ec3,
        "--format",
        "pcm",
        "--no-dither",
        "-o",
        reference.to_str().unwrap(),
    ]);
    assert_eq!(decoded.status.code(), Some(0), "{}", stderr(&decoded));
    let same = oadec(&[
        "compare",
        ec3,
        "-r",
        reference.to_str().unwrap(),
        "--no-dither",
    ]);
    assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
    for (option, says) in [
        (
            &["-p", "2"][..],
            "--presentation names one of the presentations of a TrueHD stream",
        ),
        (
            &["--reference-format", "s24le"],
            "the reference of an AC-3 or E-AC-3 stream is 32-bit float",
        ),
        (
            &["--keep-duplicates"],
            "it does not apply to an AC-3 or E-AC-3 stream",
        ),
    ] {
        let mut args = vec!["compare", ec3, "-r", reference.to_str().unwrap()];
        args.extend(option);
        let out = oadec(&args);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(2), "{option:?}: {said}");
        assert!(said.contains(says), "{option:?}: {said}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A stream put behind itself is two bitstreams, and the sequence counter of
/// the JOC payloads starts again where the second begins (TS 103 420 clause
/// 6.3.3.3). `verify` counts that, files it at the frame and fails nothing
/// on it: a splice is no fault. `--fail-on info` fails on it, as on anything
/// that was found, and a decode keeps its verdict. A stream with a frame
/// taken out has a counter that does not follow the one before it.
#[test]
fn a_splice_and_a_missing_frame_show_in_the_joc_sequence_counter() {
    let dir = temp("joc-sequence");
    let stream = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let offsets = frame_offsets(&stream);

    // the fixture is one bitstream, from its first frame
    let (code, sound) = verify_json(&fixture("authored-scene.ec3"));
    assert_eq!(code, Some(0));
    let joc = &sound["joc"];
    assert_eq!(joc["seq_count_first"], 0, "{joc}");
    assert_eq!(
        (
            &joc["seq_count_zero"],
            &joc["seq_count_restarts"],
            &joc["seq_count_gaps"]
        ),
        (
            &serde_json::json!(1),
            &serde_json::json!(0),
            &serde_json::json!(0)
        )
    );

    let twice = dir.join("twice.ec3");
    std::fs::write(&twice, [stream.as_slice(), stream.as_slice()].concat()).unwrap();
    let (code, report) = verify_json(&twice);
    assert_eq!(code, Some(0), "a splice is no fault");
    let joc = &report["joc"];
    assert_eq!(joc["seq_count_first"], 0, "{joc}");
    assert_eq!(
        (
            &joc["seq_count_zero"],
            &joc["seq_count_restarts"],
            &joc["seq_count_gaps"]
        ),
        (
            &serde_json::json!(2),
            &serde_json::json!(1),
            &serde_json::json!(0)
        )
    );
    let rule = fired(&report, "joc.sequence_restart");
    assert_eq!(rule["severity"], "info");
    assert_eq!(rule["delivery"], false);
    assert_eq!(
        (&rule["count"], &rule["magnitude"]),
        (&serde_json::json!(1), &serde_json::json!(1))
    );
    assert_eq!(rule["first"]["frame"], offsets.len(), "{rule}");
    assert!(rule["legacy_counter"].is_null(), "{rule}");
    assert_eq!(report["diagnostics"]["worst"], "info");
    assert_eq!(report["diagnostics"]["rules"].as_array().unwrap().len(), 1);
    the_rules_are_the_counters(&report);
    let path = twice.to_str().unwrap();
    let text = oadec(&["verify", path]);
    assert_eq!(text.status.code(), Some(0));
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        said.contains("seq_count 0 in 2 payloads (1 after the first, 0 payloads did not follow the one before)"),
        "{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.contains("joc.sequence_restart") && l.contains("info")),
        "{said}"
    );
    assert_eq!(
        oadec(&["verify", "--fail-on", "info", path]).status.code(),
        Some(7)
    );
    assert_eq!(
        oadec(&["verify", "--fail-on", "warning", path])
            .status
            .code(),
        Some(0)
    );
    let decoded = oadec(&[
        "decode",
        path,
        "--format",
        "pcm",
        "-o",
        dir.join("twice.f32").to_str().unwrap(),
    ]);
    assert_eq!(decoded.status.code(), Some(0), "{}", stderr(&decoded));

    // frame 10 taken out: 11 after 9
    let cut = dir.join("cut.ec3");
    std::fs::write(
        &cut,
        [&stream[..offsets[10]], &stream[offsets[11]..]].concat(),
    )
    .unwrap();
    let (code, report) = verify_json(&cut);
    assert_eq!(code, Some(0), "{}", report["diagnostics"]);
    let joc = &report["joc"];
    assert_eq!(
        (
            &joc["seq_count_zero"],
            &joc["seq_count_restarts"],
            &joc["seq_count_gaps"]
        ),
        (
            &serde_json::json!(1),
            &serde_json::json!(0),
            &serde_json::json!(1)
        )
    );
    let rule = fired(&report, "joc.sequence_gap");
    assert_eq!(rule["severity"], "info");
    assert_eq!(rule["first"]["frame"], 10, "{rule}");
    assert_eq!(rule["first_message"], "joc_seq_count 11 after 9");
    assert_eq!(report["diagnostics"]["rules"].as_array().unwrap().len(), 1);

    // The object decode follows the same counter, to forget the matrices of
    // before a splice, and says what it met: what `verify` files is what
    // the decode counts.
    for (file, says) in [
        (fixture("authored-scene.ec3"), None),
        (
            twice,
            Some(
                "splices: 1 frames restarted the sequence counter, 0 did not follow the previous one",
            ),
        ),
        (
            cut,
            Some(
                "splices: 0 frames restarted the sequence counter, 1 did not follow the previous one",
            ),
        ),
    ] {
        let out = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "--format",
            "damf",
            "-o",
            dir.join("objects").to_str().unwrap(),
        ]);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(0), "{}: {said}", file.display());
        let line = said.lines().find(|l| l.starts_with("splices:"));
        assert_eq!(line, says, "{}: {said}", file.display());
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// What the containers of a stream declare of their protection is in the
/// report of `verify`: how many declare which key identifier and which
/// lengths of the two words, and how many declare something else than the
/// container before them. The words are not read. The fixture declares one
/// thing throughout; a copy whose frame 10 names another key changes hands
/// twice, into that frame and out of it, and a copy whose frame 10 names
/// another syntax version is counted for that. Neither fails anything.
#[test]
fn what_the_containers_declare_of_their_protection_is_reported() {
    let dir = temp("declared-protection");
    let (code, sound) = verify_json(&fixture("authored-scene.ec3"));
    assert_eq!(code, Some(0));
    let frames = sound["frames"].as_u64().expect("a count of frames");
    let p = &sound["emdf"]["protection"];
    assert_eq!(p["containers"], frames, "{p}");
    assert_eq!(p["key_ids"], serde_json::json!({ "0": frames }), "{p}");
    assert_eq!(p["versions"], serde_json::json!({ "0": frames }), "{p}");
    assert_eq!(
        p["primary_bytes"],
        serde_json::json!({ "4": frames }),
        "{p}"
    );
    assert_eq!(
        p["secondary_bytes"],
        serde_json::json!({ "1": frames }),
        "{p}"
    );
    assert_eq!(
        (&p["reserved_primary_code"], &p["changes"]),
        (&serde_json::json!(0), &serde_json::json!(0))
    );
    let text = oadec(&["verify", fixture("authored-scene.ec3").to_str().unwrap()]);
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        said.lines().any(|l| l
            == format!(
                "Protection:        key_id 0 x{frames}; primary word bytes 4 x{frames}; secondary 1 x{frames}"
            )),
        "{said}"
    );

    // the key identifier is the three bits after the two of the version,
    // which follow the length word
    let other_key = with_frame_10_container(&dir, "key.ec3", |at, _| (at + 18, 3, 5));
    let (code, report) = verify_json(&other_key);
    assert_eq!(code, Some(0), "{}", report["diagnostics"]);
    let p = &report["emdf"]["protection"];
    assert_eq!(
        p["key_ids"],
        serde_json::json!({ "0": frames - 1, "5": 1 }),
        "{p}"
    );
    assert_eq!(p["changes"], 2, "{p}");
    let rule = fired(&report, "emdf.protection_changed");
    assert_eq!(rule["severity"], "info");
    assert_eq!(rule["delivery"], false);
    assert_eq!(rule["count"], 2);
    assert_eq!(
        (&rule["first"]["frame"], &rule["last"]["frame"]),
        (&serde_json::json!(10), &serde_json::json!(11)),
        "{rule}"
    );
    assert_eq!(
        rule["first_message"],
        "key_id 5, protection words of 4 and 1 bytes"
    );
    assert_eq!(report["diagnostics"]["rules"].as_array().unwrap().len(), 1);
    the_rules_are_the_counters(&report);
    let path = other_key.to_str().unwrap();
    let text = oadec(&["verify", path]);
    let said = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        said.contains("; 2 declaring another key or length than the one before"),
        "{said}"
    );
    assert_eq!(
        oadec(&["verify", "--fail-on", "info", path]).status.code(),
        Some(7)
    );

    let other_version = with_frame_10_container(&dir, "version.ec3", |at, _| (at + 16, 2, 1));
    let (code, report) = verify_json(&other_version);
    assert_eq!(code, Some(0), "{}", report["diagnostics"]);
    let p = &report["emdf"]["protection"];
    assert_eq!(
        p["versions"],
        serde_json::json!({ "0": frames - 1, "1": 1 }),
        "{p}"
    );
    assert_eq!(
        p["changes"], 0,
        "a version is not what protects a container: {p}"
    );
    let rule = fired(&report, "emdf.syntax_version");
    assert_eq!(rule["severity"], "info");
    assert_eq!(rule["count"], 1);
    assert_eq!(rule["first"]["frame"], 10, "{rule}");
    assert_eq!(rule["first_message"], "emdf_version 1");
    assert_eq!(report["diagnostics"]["rules"].as_array().unwrap().len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

/// The two tools that rewrite a field of a JOC payload find the payload by
/// the walk every command makes over the skip fields, and write at its place
/// in the frame. On the fixture one relabels the downmix configuration of
/// every payload and leaves the rest of the metadata as it was; the other
/// moves the switch offset of every steep object, all of which are in one
/// frame. Both repair the frame check, so the copies verify clean.
#[test]
fn the_tools_that_rewrite_a_joc_field_find_it_in_every_frame() {
    let dir = temp("rewrite");
    let source = fixture("authored-scene.ec3");
    let (_, before) = verify_json(&source);
    let frames = before["frames"].as_u64().expect("a count of frames");
    assert_eq!(before["joc"]["downmix_configs"], serde_json::json!([3]));
    assert_eq!(
        before["joc"]["offset_ts"],
        serde_json::json!({ "0": 930, "15": 15 })
    );

    let relabelled = dir.join("config.ec3");
    let out = oadec(&[
        "eac3-joc-config",
        source.to_str().unwrap(),
        "-o",
        relabelled.to_str().unwrap(),
        "--dmx-config",
        "0",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (code, after) = verify_json(&relabelled);
    assert_eq!(code, Some(0), "{}", after["diagnostics"]);
    assert_eq!(after["joc"]["downmix_configs"], serde_json::json!([0]));
    assert_eq!(after["frames"], frames);
    for key in [
        "parsed",
        "errors",
        "size_mismatches",
        "non_zero_padding",
        "objects_per_payload",
        "offset_ts",
        "steep_objects",
    ] {
        assert_eq!(after["joc"][key], before["joc"][key], "joc.{key}");
    }
    assert_eq!(after["emdf"], before["emdf"]);
    // three bits of a payload and the two bytes of the frame check, in every
    // frame and nowhere else
    let old = std::fs::read(&source).unwrap();
    let new = std::fs::read(&relabelled).unwrap();
    assert_eq!(old.len(), new.len());
    let offsets = frame_offsets(&old);
    for (n, &at) in offsets.iter().enumerate() {
        let end = offsets.get(n + 1).copied().unwrap_or(old.len());
        let differing = (at..end).filter(|&i| old[i] != new[i]).count();
        assert!((1..=4).contains(&differing), "frame {n}: {differing}");
    }

    let moved = dir.join("offset.ec3");
    let out = oadec(&[
        "eac3-joc-offset",
        source.to_str().unwrap(),
        "-o",
        moved.to_str().unwrap(),
        "--offset-ts-bits",
        "3",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
    assert!(
        said.contains(&format!("in 15 fields of 1 of {frames} frames")),
        "{said}"
    );
    let (code, after) = verify_json(&moved);
    assert_eq!(code, Some(0), "{}", after["diagnostics"]);
    // the decoder's offset is one more than the bits that carry it
    assert_eq!(
        after["joc"]["offset_ts"],
        serde_json::json!({ "0": 930, "4": 15 })
    );
    assert_eq!(after["joc"]["downmix_configs"], serde_json::json!([3]));
    assert_eq!(after["emdf"], before["emdf"]);
    std::fs::remove_dir_all(&dir).ok();
}

/// A decode reads nothing of the record of a block, so the decoder makes
/// none unless it is asked. Two commands go by it: `eac3-blocks` prints it,
/// with the exponents and the pointers of every channel under `--detail`,
/// and `eac3-ecpl-inject` rewrites the coupling of a frame from it. Both ask
/// for it, and say of the fixture what they said when every decode made it.
#[test]
fn the_commands_that_go_by_the_record_of_a_block_ask_for_it() {
    let dir = temp("block-records");
    let ec3 = fixture("authored-scene.ec3");
    let name = ec3.to_str().unwrap();

    let blocks = oadec(&["eac3-blocks", name, "--frame", "0", "--detail"]);
    assert_eq!(blocks.status.code(), Some(0), "{}", stderr(&blocks));
    let said = String::from_utf8(blocks.stdout).unwrap();
    let starting = |with: &str| said.lines().filter(|l| l.starts_with(with)).count();
    // six blocks, each with its record, and five channels and the LFE in each
    assert_eq!(starting("block "), 6, "{said}");
    assert_eq!(starting("  BlockInfo {"), 6, "{said}");
    assert_eq!(starting("    exps ["), 36, "{said}");
    assert_eq!(starting("    bap  ["), 36, "{said}");
    // without `--detail` the record and not the two lists
    let plain = oadec(&["eac3-blocks", name, "--frame", "0"]);
    let said = String::from_utf8(plain.stdout).unwrap();
    assert_eq!(
        said.lines()
            .filter(|l| l.starts_with("  BlockInfo {"))
            .count(),
        6
    );
    assert!(!said.contains("    exps ["), "{said}");

    let out = dir.join("injected.ec3");
    let inject = oadec(&["eac3-ecpl-inject", name, "-o", out.to_str().unwrap()]);
    assert_eq!(inject.status.code(), Some(0), "{}", stderr(&inject));
    let said = String::from_utf8(inject.stdout).unwrap();
    assert!(
        said.starts_with("enhanced coupling injected into 63 of 63 frames"),
        "{said}"
    );
    // and what it wrote is a stream of the same frames, every one with
    // enhanced coupling, that `verify` has nothing to say of
    let verified = oadec(&["verify", "--json", out.to_str().unwrap()]);
    assert_eq!(verified.status.code(), Some(0), "{}", stderr(&verified));
    let report: serde_json::Value = serde_json::from_slice(&verified.stdout).unwrap();
    assert_eq!(report["clean"], true, "{report}");
    assert_eq!(report["frames"], 63);
    assert_eq!(report["ecpl_frames"], 63);
    std::fs::remove_dir_all(&dir).ok();
}

/// What the fixture decodes to, held to the levels it gave when this was
/// written: the root mean square and the peak of each of its six channels,
/// without dither, to one part in a hundred thousand. Nothing else here
/// looked at the samples of an E-AC-3 decode. A mutation that decoded the
/// LFE over the last full-bandwidth channel passed every test of the suite:
/// the LFE of the fixture is silent, and what the mutation did to the right
/// surround, whose level it moves by one part in two thousand, no test saw.
#[test]
fn the_fixture_decodes_to_the_levels_it_gave() {
    let dir = temp("levels");
    let out = dir.join("fixture.pcm");
    let ec3 = fixture("authored-scene.ec3");
    let run = oadec(&[
        "decode",
        ec3.to_str().unwrap(),
        "--format",
        "pcm",
        "--no-dither",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let bytes = std::fs::read(&out).unwrap();
    // 63 frames of 1 536 samples, six channels of 32-bit floats in the
    // order of a WAVE file
    const FRAMES: usize = 63 * 1536;
    assert_eq!(bytes.len(), FRAMES * 6 * 4);
    let levels: [(&str, f64, f64); 6] = [
        ("L", 0.022_128_263_979, 0.031_636_424_363),
        ("R", 0.022_128_354_170, 0.031_620_368_361),
        ("C", 0.000_496_822_990, 0.080_135_352_910),
        ("LFE", 0.0, 0.0),
        ("Ls", 0.020_473_131_045, 0.055_324_587_971),
        ("Rs", 0.018_629_814_817, 0.054_464_608_431),
    ];
    let (frames, rest) = bytes.as_chunks::<24>();
    assert!(rest.is_empty());
    for (ch, (name, rms, peak)) in levels.into_iter().enumerate() {
        let samples = frames.iter().map(|frame| {
            let at = ch * 4;
            f64::from(f32::from_le_bytes([
                frame[at],
                frame[at + 1],
                frame[at + 2],
                frame[at + 3],
            ]))
        });
        let (mut squares, mut top) = (0.0f64, 0.0f64);
        for v in samples {
            squares += v * v;
            top = top.max(v.abs());
        }
        let got = (squares / FRAMES as f64).sqrt();
        assert!(
            (got - rms).abs() <= rms * 1e-5,
            "{name}: a root mean square of {got}, not {rms}"
        );
        assert!(
            (top - peak).abs() <= peak * 1e-5,
            "{name}: a peak of {top}, not {peak}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A copy of the fixture whose JOC payloads say a clip gain of 1.5 from the
/// thirty-first frame on, where they said 1: `joc_clipgain_y`, five bits,
/// fifteen bits into the payload. The frame checks are repaired.
fn with_two_clip_gains(dir: &Path) -> PathBuf {
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let mut frame = 0;
    let changed = rewrite_frames(&mut bytes, |parsed| {
        frame += 1;
        if frame <= 30 {
            return Vec::new();
        }
        joc_payload_bits(parsed)
            .into_iter()
            .map(|at| (at + 15, 5, 16))
            .collect()
    });
    assert_eq!(changed, 33);
    let file = dir.join("two-clip-gains.ec3");
    std::fs::write(&file, bytes).unwrap();
    file
}

/// What `verify` prints of a stream, but for the line that is a time, and
/// the code it leaves with.
fn verify_lines(file: &Path, more: &[&str]) -> (Option<i32>, Vec<String>) {
    let mut args = vec!["verify"];
    args.extend_from_slice(more);
    args.push(file.to_str().unwrap());
    let out = oadec(&args);
    let lines = String::from_utf8(out.stdout)
        .expect("text")
        .lines()
        .filter(|line| !line.starts_with("Speed:"))
        .map(str::to_string)
        .collect();
    (out.status.code(), lines)
}

/// The report of `verify --json`, but for the field that is a time.
fn verify_fields(file: &Path, more: &[&str]) -> (Option<i32>, Value) {
    let mut args = vec!["verify", "--json"];
    args.extend_from_slice(more);
    args.push(file.to_str().unwrap());
    let out = oadec(&args);
    let mut report: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    report
        .as_object_mut()
        .expect("an object")
        .remove("seconds")
        .expect("the time it took");
    (out.status.code(), report)
}

/// `verify` reads what a stream says and does not listen to it. One figure a
/// report can have is of the samples: where the JOC payloads of a stream
/// carry more than one clip gain, the peak of the core under each. A report
/// has it where the samples are made, which is `verify --decode`, and is the
/// same without them line for line but for that one. `info` never listens,
/// and does not have it. What the payloads say of the clip gains, both have.
#[test]
fn the_core_level_under_each_clip_gain_is_said_where_the_samples_are_made() {
    let dir = temp("clip-gains");
    let file = with_two_clip_gains(&dir);
    let (code, lines) = verify_lines(&file, &[]);
    assert_eq!(code, Some(0), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.starts_with("JOC clip gain:")),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.starts_with("JOC core level:")),
        "a report made without the samples has a figure of them: {lines:?}"
    );
    let (decoded_code, decoded) = verify_lines(&file, &["--decode"]);
    assert_eq!(decoded_code, code);
    let level: Vec<String> = decoded
        .iter()
        .filter(|line| line.starts_with("JOC core level:"))
        .cloned()
        .collect();
    assert_eq!(
        level,
        [
            "JOC core level:    1.000: core peak 0.080, mean 0.055, x gain 0.080 (30); 1.500: core peak 0.080, mean 0.053, x gain 0.120 (33)"
        ]
    );
    let but_for_it: Vec<String> = decoded
        .into_iter()
        .filter(|line| !line.starts_with("JOC core level:"))
        .collect();
    assert_eq!(but_for_it, lines);
    // a stream that comes in on standard input is asked the same
    let of_the_gains = |args: &[&str]| -> Vec<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(args)
            .stdin(std::fs::File::open(&file).unwrap())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), code, "{out:?}");
        let text = String::from_utf8(out.stdout).expect("text");
        let gains = text.lines().filter(|line| line.starts_with("JOC c"));
        gains.map(String::from).collect()
    };
    let gain = lines.iter().find(|line| line.starts_with("JOC clip gain:"));
    let gain = gain.unwrap().clone();
    assert_eq!(of_the_gains(&["verify", "-"]), std::slice::from_ref(&gain));
    assert_eq!(
        of_the_gains(&["verify", "--decode", "-"]),
        [gain, level[0].clone()]
    );
    let info = oadec(&["info", file.to_str().unwrap()]);
    let info = String::from_utf8(info.stdout).expect("text");
    assert!(info.contains("JOC clip gain:"), "{info}");
    assert!(!info.contains("JOC core level:"), "{info}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What `verify` says of a stream does not depend on whether it listens to
/// it: with `--decode`, which makes the samples of every frame, it prints
/// and reports what it does without, of a sound stream, of one with a frame
/// whose check fails, of one cut off inside a frame and of one with a frame
/// taken out.
#[test]
fn verify_says_the_same_whether_or_not_it_makes_the_samples() {
    let dir = temp("unheard");
    let clean = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let frame_bytes = FrameHeader::parse(&clean).unwrap().frame_bytes;
    let mut failed_check = clean.clone();
    failed_check[11 * frame_bytes - 1] ^= 0x01;
    let cut_off = clean[..20 * frame_bytes + frame_bytes / 3].to_vec();
    let mut one_out = clean[..10 * frame_bytes].to_vec();
    one_out.extend_from_slice(&clean[11 * frame_bytes..]);
    let streams = [
        ("clean", clean, 0),
        ("failed-check", failed_check, 7),
        ("cut-off", cut_off, 7),
        ("one-out", one_out, 0),
    ];
    for (name, bytes, code) in streams {
        let file = dir.join(format!("{name}.ec3"));
        std::fs::write(&file, bytes).unwrap();
        let (said, lines) = verify_lines(&file, &[]);
        assert_eq!(said, Some(code), "{name}: {lines:?}");
        assert_eq!(verify_lines(&file, &["--decode"]), (said, lines), "{name}");
        let (said, report) = verify_fields(&file, &[]);
        assert_eq!(said, Some(code), "{name}");
        assert_eq!(
            verify_fields(&file, &["--decode"]),
            (said, report),
            "{name}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What the decoder puts in the coefficients of one channel that got no
/// bits, frame by frame and block by block: the coefficient, and the value
/// over its exponent as a whole number of `2^-15`, which is the unit of the
/// dither.
fn dither_of(bytes: &[u8], ch: usize) -> Vec<Vec<Vec<(usize, i64)>>> {
    let mut noise = Noise::default();
    let opts = FrameOptions {
        block_info: true,
        ..FrameOptions::default()
    };
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let n = FrameHeader::parse(&bytes[pos..])
            .expect("a frame header")
            .frame_bytes;
        let frame = Frame::parse(&bytes[pos..pos + n], &mut noise, opts).expect("the frame parses");
        frames.push(
            frame
                .blocks
                .iter()
                .map(|block| {
                    let info = block.info.as_ref().expect("the record was asked for");
                    (0..info.endmant[ch])
                        .filter(|&bin| info.bap[ch][bin] == 0)
                        .map(|bin| {
                            let scaled = block.coeffs[ch][bin]
                                * 2f64.powi(i32::from(info.exps[ch][bin]) + 15);
                            assert!(scaled == scaled.round(), "coefficient {bin}: {scaled}");
                            (bin, scaled as i64)
                        })
                        .collect()
                })
                .collect(),
        );
        pos += n;
    }
    frames
}

fn values(block: &[(usize, i64)], count: usize) -> Vec<i64> {
    block[..count].iter().map(|&(_, v)| v).collect()
}

/// The dither. The scene leaves the centre channel silent, so where a frame
/// has no bits for one of its coefficients the decoder writes its dither
/// over the exponent and nothing else. Dolby's decoder writes these numbers
/// there: its decode of this file, less a decode without dither, taken back
/// through the transform. Every frame of an independent E-AC-3 substream
/// starts its dither from the 16 bits that end 18 bits before its end; the
/// second and the third frame of the file end in 0x150A and 0xB7AB.
#[test]
fn the_dither_of_a_frame_is_the_one_dolbys_decoder_draws_for_it() {
    let bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let got = dither_of(&bytes, 1);
    assert_eq!((got[1][0].len(), got[1][0][0].0), (42, 79));
    assert_eq!(
        values(&got[1][0], 10),
        [
            5160, 644, 6368, -14688, -344, 19623, 10367, -4308, 5918, 2579
        ]
    );
    assert_eq!(
        values(&got[1][3], 10),
        [
            -4102, -2311, 3430, -2540, 8292, -13041, 9759, -5577, 18694, 13336
        ]
    );
    assert_eq!((got[2][0].len(), got[2][0][0].0), (24, 85));
    assert_eq!(
        values(&got[2][0], 10),
        [
            4005, 10990, -795, -15871, 8027, -4855, 784, -3025, 5714, 480
        ]
    );
    assert_eq!(
        values(&got[2][4], 10),
        [
            -13732, -1339, -1742, -912, 7215, -8223, -4961, -12412, 1553, 8968
        ]
    );
}

/// The tail word is what a frame starts from, and all it starts from: a copy
/// of the file in which the third frame ends in the word of the second draws,
/// in the third frame, what the second drew, and the frames around it draw
/// what they drew before. Dolby's decode of such a copy does the same.
#[test]
fn a_frame_given_the_tail_word_of_another_draws_what_that_one_drew() {
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let before = dither_of(&bytes, 1);
    let mut index = 0;
    let changed = rewrite_frames(&mut bytes, |frame| {
        index += 1;
        if index == 3 {
            // the 16 bits before `auxdatae`, the bit after it and the CRC
            vec![(frame.header.frame_bytes * 8 - 34, 16, 0x150A)]
        } else {
            Vec::new()
        }
    });
    assert_eq!(changed, 1);
    let got = dither_of(&bytes, 1);
    // the third frame has 24 such coefficients where the second has 42
    for blk in 0..6 {
        assert_eq!(
            values(&got[2][blk], 24),
            values(&before[1][blk], 24),
            "block {blk}"
        );
        assert_ne!(values(&got[2][blk], 24), values(&before[2][blk], 24));
    }
    assert_eq!(got[1], before[1]);
    assert_eq!(got[3], before[3]);
}

/// The coefficients of every block of one frame, with the dither and without.
fn coefficients_of_frame(
    bytes: &[u8],
    index: usize,
    dither: bool,
) -> (Vec<Vec<[f64; 256]>>, Vec<usize>) {
    let mut noise = Noise::default();
    let opts = FrameOptions {
        dither,
        block_info: true,
        ..FrameOptions::default()
    };
    let mut pos = 0;
    for _ in 0..index {
        pos += FrameHeader::parse(&bytes[pos..])
            .expect("a frame header")
            .frame_bytes;
    }
    let n = FrameHeader::parse(&bytes[pos..])
        .expect("a frame header")
        .frame_bytes;
    let frame = Frame::parse(&bytes[pos..pos + n], &mut noise, opts).expect("the frame parses");
    let first = frame.blocks[0]
        .info
        .as_ref()
        .expect("the record was asked for");
    assert!(first.cplinu && !first.ecplinu, "the frame is not coupled");
    (
        frame.blocks.iter().map(|b| b.coeffs.clone()).collect(),
        first.endmant.clone(),
    )
}

/// The coupled part of a channel. Where the coupling channel has no bits for
/// a coefficient, each channel coupled into it takes a dither of its own,
/// from the second of its two states, scaled by the exponent of the coupling
/// channel and by the channel's coupling coordinate, which is one number over
/// a sub-band of twelve coefficients. So what two channels get there, each
/// over the run of its own second state, stand in one ratio over a sub-band:
/// the ratio of their coordinates. They do not if a channel draws from
/// another state, or out of order, or if the frame is not seeded from its
/// word (0x150A, the second frame of the file).
#[test]
fn the_coupled_part_of_a_channel_draws_the_run_of_its_second_state() {
    let bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let (on, endmant) = coefficients_of_frame(&bytes, 1, true);
    let (off, _) = coefficients_of_frame(&bytes, 1, false);
    // left and right, the first and the third coded channel
    let (a, b) = (0usize, 2usize);
    let start = endmant[a];
    assert_eq!(
        endmant[b], start,
        "the two channels are coupled from one coefficient on"
    );
    let mut dither = oadec_eac3::dither::Dither::new();
    dither.seed_from_frame(0x150A);
    let (mut judged, mut bands) = (0usize, 0usize);
    for blk in 0..6 {
        // the coefficients of the coupling channel that got no bits: where
        // the dither changes anything in any channel
        let bare: Vec<usize> = (start..256)
            .filter(|&bin| (0..5).any(|ch| on[blk][ch][bin] != off[blk][ch][bin]))
            .collect();
        let mut ratio_of_band: Option<(usize, f64)> = None;
        for &bin in &bare {
            let (va, vb) = (dither.coupled(blk, a), dither.coupled(blk, b));
            let (da, db) = (
                on[blk][a][bin] - off[blk][a][bin],
                on[blk][b][bin] - off[blk][b][bin],
            );
            if va == 0.0 || vb == 0.0 || da == 0.0 || db == 0.0 {
                continue;
            }
            let ratio = (da / va) / (db / vb);
            let band = (bin - start) / 12;
            match ratio_of_band {
                Some((of, known)) if of == band => {
                    assert!(
                        // each of the four values is rounded to 15 bits
                        (ratio / known - 1.0).abs() < 4.0 / 16384.0,
                        "block {blk}, coefficient {bin}: {ratio} where the sub-band had {known}"
                    );
                    judged += 1;
                }
                _ => {
                    ratio_of_band = Some((band, ratio));
                    bands += 1;
                }
            }
        }
    }
    assert!(
        judged >= 60 && bands >= 6,
        "only {judged} coefficients of {bands} sub-bands to go by"
    );
}

/// `--joc-tap` dumps what the object path holds beside a decode that is the
/// one without it: the files written are the same to the byte, the tap is not
/// an override of the loss report, and a decode that reconstructs no objects
/// refuses it.
#[test]
fn a_joc_tap_leaves_the_objects_unchanged() {
    let dir = temp("tap");
    let file = fixture("authored-scene.ec3");
    let run = |name: &str, flags: &[&str]| {
        let report = dir.join(format!("{name}.json"));
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", file.to_str().unwrap(), "--format", "damf"])
            .args(flags)
            .arg("--loss-report")
            .arg(&report)
            .arg("-o")
            .arg(dir.join(name))
            .output()
            .expect("run oadec");
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let files: Vec<Vec<u8>> = ["atmos", "atmos.metadata", "atmos.audio"]
            .iter()
            .map(|ext| std::fs::read(dir.join(format!("{name}.{ext}"))).unwrap())
            .collect();
        let report: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        (stderr(&out), files, report)
    };
    let (_, plain, plain_report) = run("plain", &[]);
    let dump = dir.join("dump");
    let (err, tapped, report) = run("plain", &["--joc-tap", dump.to_str().unwrap()]);
    assert!(tapped == plain, "--joc-tap changed what the decode wrote");
    assert_eq!(report, plain_report, "{report}");
    assert!(!err.contains("measurement overrides"), "{err}");
    assert!(err.contains("joc tap: "), "{err}");

    let index: Value =
        serde_json::from_slice(&std::fs::read(dump.join("index.json")).unwrap()).unwrap();
    let slots = index["slots"].as_array().unwrap().len();
    let (channels, objects) = (
        index["channels"].as_u64().unwrap() as usize,
        index["objects"].as_u64().unwrap() as usize,
    );
    assert!(slots > 0 && channels > 0 && objects > 0, "{index}");
    let size = |name: &str| std::fs::metadata(dump.join(name)).unwrap().len() as usize;
    assert_eq!(size("downmix.f64"), slots * channels * 64 * 2 * 8);
    assert_eq!(size("matrix.f64"), slots * objects * channels * 64 * 8);
    assert_eq!(size("objects.f64"), slots * objects * 64 * 2 * 8);

    // a directory that holds files is not written over
    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "--joc-tap",
        dump.to_str().unwrap(),
        "-o",
        dir.join("again").to_str().unwrap(),
    ]);
    assert_ne!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("holds files"), "{}", stderr(&out));
    // and it is refused before the decode it follows writes anything
    assert!(!dir.join("again.atmos").exists());
    assert!(!dir.join("again.atmos.audio").exists());

    // a dump that fails leaves nothing half written: a file stands where
    // the directory would be made
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, b"a file").unwrap();
    let out = oadec(&[
        "decode",
        file.to_str().unwrap(),
        "--format",
        "damf",
        "--joc-tap",
        blocked.to_str().unwrap(),
        "-o",
        dir.join("blocked-out").to_str().unwrap(),
    ]);
    assert_ne!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(std::fs::read(&blocked).unwrap(), b"a file");

    // samples reconstruct no objects, and a TrueHD stream has no JOC
    for (stream, format) in [
        (file.clone(), "wav"),
        (fixture("authored-scene.mlp"), "damf"),
    ] {
        let out = oadec(&[
            "decode",
            stream.to_str().unwrap(),
            "--format",
            format,
            "--joc-tap",
            dir.join("refused").to_str().unwrap(),
            "-o",
            dir.join("refused-out").to_str().unwrap(),
        ]);
        assert_eq!(out.status.code(), Some(2), "{format}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("--joc-tap reads the JOC object decode"),
            "{format}: {}",
            stderr(&out)
        );
        assert!(!dir.join("refused").exists());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Writes to `dir` a copy of the fixture whose frame 10 container codes
/// `protection_length_primary` as 11, a word of 128 bits where the fixture
/// writes 32 (clause H.2.2.4.1, Table H.2.5). Nothing else of the frame
/// moves and its check is repaired. The container is the last thing its
/// skip fields hold, so the bytes there end inside the longer word: the
/// payloads before it are whole, and its protection is cut.
fn with_frame_10_protection_cut(dir: &Path, name: &str) -> PathBuf {
    let mut bytes = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let mut index = 0;
    let changed = rewrite_frames(&mut bytes, |frame| {
        index += 1;
        if index != 11 {
            return Vec::new();
        }
        let mut fields = Vec::new();
        for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
            for (i, read) in container::candidates(skip) {
                let Ok((c, declared)) = read else { continue };
                assert_eq!(
                    (c.protection.primary_code, c.protection.secondary_code),
                    (2, 1),
                    "a primary word of 32 bits and a secondary word of 8"
                );
                // what follows the container in its skip field is fewer
                // than the twelve bytes the longer word needs
                let after = skip.len() - (i + 4 + declared);
                assert!(after < 12, "{after} bytes after the container");
                // the two bits of the primary length stand four bits in
                // front of the words
                let start = skip_bit + 8 * (i + 4);
                fields.push((start + c.protection.bits_offset - 4, 2, 3));
            }
        }
        assert_eq!(fields.len(), 1, "frame 10 carries one container");
        fields
    });
    assert_eq!(changed, 1);
    let file = dir.join(name);
    std::fs::write(&file, &bytes).unwrap();
    file
}

/// A container whose data ends inside its protection word has its payloads
/// whole. Before round 7 the read of the word failed, the container did not open,
/// and the frame is filed as one with no container, `emdf.missing_container`.
/// Round 7 names what is wrong: `emdf.protection_truncated`, an error (plan
/// K6), filed once at frame 10, and no missing container. The verdict is
/// the one it was, exit 7, and the payloads of the cut container are not
/// used (plan section 4, P2).
#[test]
fn verify_names_a_truncated_protection_word_and_not_a_missing_container() {
    let dir = temp("protection-cut");
    let file = with_frame_10_protection_cut(&dir, "cut.ec3");
    let (code, report) = verify_json(&file);
    assert_eq!(code, Some(7), "{}", report["diagnostics"]);
    let ids: Vec<&str> = report["diagnostics"]["rules"]
        .as_array()
        .expect("the rules that fired")
        .iter()
        .map(|rule| rule["id"].as_str().unwrap())
        .collect();
    assert!(
        !ids.contains(&"emdf.missing_container"),
        "the container is there and its payloads are whole: {ids:?}"
    );
    let rule = fired(&report, "emdf.protection_truncated");
    assert_eq!(rule["severity"], "error");
    assert_eq!(rule["count"], 1);
    assert_eq!(
        (&rule["first"]["frame"], &rule["last"]["frame"]),
        (&serde_json::json!(10), &serde_json::json!(10)),
        "{rule}"
    );
    assert_eq!(report["failures"]["missing_containers"], 0, "{report}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Every JSON report that says what the containers declare of their
/// protection says too that the words were not checked: `verify`, `emdf`
/// and `info`, on the E-AC-3 and on the TrueHD fixture, carry
/// `protection.verification: "not_attempted"`. oadec has no key, and how a
/// word is computed is not public (ETSI TS 102 366 clause H.2.2.4.3).
#[test]
fn every_json_report_says_the_protection_was_not_checked() {
    for (name, family) in [
        ("authored-scene.ec3", "emdf"),
        ("authored-scene.mlp", "extra"),
    ] {
        let path = fixture(name);
        for command in ["verify", "emdf", "info"] {
            let out = oadec(&[command, "--json", path.to_str().unwrap()]);
            let report: Value = serde_json::from_slice(&out.stdout)
                .unwrap_or_else(|e| panic!("{command} --json {name}: {e}: {}", stderr(&out)));
            let protection = if command == "emdf" {
                &report["protection"]
            } else {
                &report[family]["protection"]
            };
            assert!(
                protection["containers"].as_u64().is_some_and(|n| n > 0),
                "{command} {name}: {protection}"
            );
            assert_eq!(
                protection["verification"], "not_attempted",
                "{command} --json {name}: {protection}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Round 8, WP1: `--joc-compat standard|dolby`.

/// The files a decode made: (name, bytes), in name order.
type Made = Vec<(String, Vec<u8>)>;

/// What one `decode` wrote: its exit code, its stderr, and every file it made
/// in `dir` (name, bytes), in name order -- the output at `dir/out`, and the
/// loss report beside it for an object output. The output goes to the same
/// path every time, so that two runs say the same paths on stderr.
fn compat_decode(
    dir: &Path,
    file: &Path,
    format: &str,
    flags: &[&str],
) -> (Option<i32>, String, Made) {
    for entry in std::fs::read_dir(dir).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
    cmd.args(["decode", file.to_str().unwrap(), "--format", format])
        .args(flags);
    if matches!(format, "damf" | "adm") {
        cmd.arg("--loss-report").arg(dir.join("out.loss.json"));
    }
    let out = cmd
        .arg("-o")
        .arg(dir.join("out"))
        .output()
        .expect("run oadec");
    let mut files: Made = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read(&path).unwrap())
        })
        .collect();
    files.sort();
    (out.status.code(), steady(&stderr(&out)), files)
}

/// Stderr without what changes from run to run: the time a decode took,
/// after `decode errors` on the `core:` line of an E-AC-3 object decode and
/// on the `speed:` line of a TrueHD decode.
fn steady(err: &str) -> String {
    err.lines()
        .filter(|l| !l.starts_with("speed: "))
        .map(|l| match l.find("decode errors") {
            Some(at) if l.starts_with("core: ") => &l[..at + "decode errors".len()],
            _ => l,
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The JOC fixture twice over: a splice of the sequence counter where the
/// second copy starts, so that the splice rule has something to act on.
fn joc_spliced(dir: &Path) -> PathBuf {
    let once = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let path = dir.join("twice.ec3");
    std::fs::write(&path, [once.as_slice(), once.as_slice()].concat()).unwrap();
    path
}

/// Round 10, V6: `dolby` is the default. The decode without the flag is
/// `--joc-compat dolby` to the byte -- the DAMF set and the ADM BWF file, the
/// loss report with its `policy`, the exit code -- on the JOC fixture and on
/// it spliced to itself, and is not `--joc-compat standard`. A default is not
/// announced: stderr is that of `--joc-compat dolby` without its line, and a
/// decode with no JOC objects to act on says nothing of the mode.
#[test]
fn joc_compat_dolby_is_the_default_and_is_not_announced() {
    let work = temp("compat-default");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    for file in [fixture("authored-scene.ec3"), spliced] {
        for format in ["damf", "adm"] {
            let plain = compat_decode(&out, &file, format, &[]);
            let dolby = compat_decode(&out, &file, format, &["--joc-compat", "dolby"]);
            let standard = compat_decode(&out, &file, format, &["--joc-compat", "standard"]);
            assert_eq!(plain.0, Some(0), "{format}: {}", plain.1);
            assert!(!plain.2.is_empty(), "{format}: nothing written");
            assert_eq!(plain.0, dolby.0, "{format}: the exit code");
            assert!(!plain.1.contains("joc compat"), "{}", plain.1);
            let said = "joc compat: dolby (the first frame, a splice and a gap decoded as \
                        Dolby Reference Player 4.3 was measured to behave)\n";
            assert_eq!(dolby.1.matches(said).count(), 1, "{}", dolby.1);
            assert_eq!(dolby.1.replacen(said, "", 1), plain.1, "{format}: stderr");
            assert_eq!(
                plain.2.iter().map(|f| &f.0).collect::<Vec<_>>(),
                dolby.2.iter().map(|f| &f.0).collect::<Vec<_>>(),
                "{format}: the files"
            );
            for (a, b) in plain.2.iter().zip(&dolby.2) {
                assert!(a.1 == b.1, "{format}: {} differs from dolby", a.0);
            }
            assert!(plain.2 != standard.2, "{format}: the default is standard");
        }
    }
    // nothing to act on: a decode to samples, and a TrueHD stream
    for (file, format) in [
        (fixture("authored-scene.ec3"), "wav"),
        (fixture("authored-scene.mlp"), "damf"),
    ] {
        let plain = compat_decode(&out, &file, format, &[]);
        assert_eq!(plain.0, Some(0), "{format}: {}", plain.1);
        assert!(!plain.1.contains("joc compat"), "{format}: {}", plain.1);
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// `--joc-compat standard` is the decode of 0.12.0, the default then: it
/// says nothing of the mode on stderr, as the default does not, and writes
/// no `policy` in the loss report; where the two differ it is in the object
/// audio and `policy` only, the stderr and the exit code being the
/// default's, on the JOC fixture and on it spliced to itself.
#[test]
fn joc_compat_standard_is_the_old_default() {
    let work = temp("compat-standard");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    for file in [fixture("authored-scene.ec3"), spliced] {
        for format in ["damf", "adm"] {
            let plain = compat_decode(&out, &file, format, &[]);
            let standard = compat_decode(&out, &file, format, &["--joc-compat", "standard"]);
            assert_eq!(standard.0, Some(0), "{format}: {}", standard.1);
            assert_eq!(plain.0, standard.0, "{format}: the exit code");
            assert_eq!(plain.1, standard.1, "{format}: stderr");
            assert!(!standard.1.contains("joc compat"), "{}", standard.1);
            let names = |f: &Made| f.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
            assert_eq!(names(&plain.2), names(&standard.2), "{format}: the files");
            for (a, b) in plain.2.iter().zip(&standard.2) {
                if a.0 == "out.loss.json" {
                    let mut plain: Value = serde_json::from_slice(&a.1).unwrap();
                    let standard: Value = serde_json::from_slice(&b.1).unwrap();
                    assert!(standard.get("policy").is_none(), "{standard}");
                    let policy = plain.as_object_mut().unwrap().remove("policy");
                    assert_eq!(policy.unwrap()["joc_compat"], "dolby");
                    assert_eq!(plain, standard, "{format}: the rest of the loss report");
                } else if !(a.0.ends_with(".atmos.audio") || a.0.ends_with(".wav")) {
                    assert!(a.1 == b.1, "{format}: {} differs", a.0);
                }
            }
        }
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// `--joc-compat dolby` says so on stderr, once, and changes the object
/// audio and the loss report's `policy` and nothing else: the exit code, the
/// rest of stderr, the metadata and the header of the DAMF set are those of
/// `--joc-compat standard`, and the loss report is too but for `policy`,
/// which names the three rules and is not written under `standard` (decision
/// D20 of round 8). On the spliced fixture the audio differs.
#[test]
fn joc_compat_dolby_is_said_and_changes_only_the_object_audio() {
    let work = temp("compat-dolby");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    let line = "joc compat: dolby (the first frame, a splice and a gap decoded as Dolby \
                Reference Player 4.3 was measured to behave)\n";
    let plain = compat_decode(&out, &spliced, "damf", &["--joc-compat", "standard"]);
    let dolby = compat_decode(&out, &spliced, "damf", &["--joc-compat", "dolby"]);
    assert_eq!(plain.0, Some(0), "{}", plain.1);
    assert_eq!(dolby.0, plain.0, "the exit code: {}", dolby.1);
    assert_eq!(dolby.1.matches(line).count(), 1, "{}", dolby.1);
    assert_eq!(dolby.1.replacen(line, "", 1), plain.1, "the rest of stderr");
    let names = |f: &[(String, Vec<u8>)]| f.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
    assert_eq!(names(&plain.2), names(&dolby.2));
    assert!(names(&plain.2).iter().any(|n| n == "out.loss.json"));
    let mut audio_differs = false;
    for (a, b) in plain.2.iter().zip(&dolby.2) {
        if a.0.ends_with(".atmos.audio") {
            audio_differs = a.1 != b.1;
        } else if a.0 == "out.loss.json" {
            let plain: Value = serde_json::from_slice(&a.1).unwrap();
            let mut dolby: Value = serde_json::from_slice(&b.1).unwrap();
            assert!(plain.get("policy").is_none(), "{plain}");
            let policy = dolby
                .as_object_mut()
                .unwrap()
                .remove("policy")
                .expect("a policy under dolby");
            assert_eq!(
                policy,
                serde_json::json!({
                    "joc_compat": "dolby",
                    "first_frame": "own-matrix",
                    "splice": "mute-keep-own",
                    "gap": "reset-ramp",
                })
            );
            assert_eq!(dolby, plain, "the rest of the loss report");
        } else {
            assert!(a.1 == b.1, "{} differs", a.0);
        }
    }
    assert!(
        audio_differs,
        "--joc-compat dolby did not reach the objects"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

/// Round 10: `--joc-compat dolby-unmuted` says its own line once and names
/// its rules in the loss report's `policy`; its objects are those of `dolby`
/// where nothing is spliced (the fixture once), and where something is (the
/// fixture spliced to itself) they are not `dolby`'s, whose splice is muted,
/// but `standard`'s: the fixture's first frame is silent, so the first-frame
/// rule has nothing to act on there (the engine's unit test sets the three
/// rules apart on frames that carry a signal).
#[test]
fn joc_compat_dolby_unmuted_is_dolby_but_for_the_splice() {
    let work = temp("compat-unmuted");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    let line = "joc compat: dolby-unmuted (the first frame and a gap decoded as Dolby \
                Reference Player 4.3 was measured to behave; a splice as the standard \
                reads it, not muted)\n";
    let audio = |made: &Made| {
        made.iter()
            .find(|f| f.0.ends_with(".atmos.audio"))
            .expect("the DAMF audio")
            .1
            .clone()
    };
    let once = fixture("authored-scene.ec3");
    let unmuted = compat_decode(&out, &once, "damf", &["--joc-compat", "dolby-unmuted"]);
    let dolby = compat_decode(&out, &once, "damf", &["--joc-compat", "dolby"]);
    assert_eq!(unmuted.0, Some(0), "{}", unmuted.1);
    assert_eq!(unmuted.1.matches(line).count(), 1, "{}", unmuted.1);
    assert!(audio(&unmuted.2) == audio(&dolby.2), "no splice: as dolby");
    let plain = compat_decode(&out, &spliced, "damf", &["--joc-compat", "standard"]);
    let dolby = compat_decode(&out, &spliced, "damf", &["--joc-compat", "dolby"]);
    let unmuted = compat_decode(&out, &spliced, "damf", &["--joc-compat", "dolby-unmuted"]);
    assert_eq!(unmuted.0, plain.0, "the exit code: {}", unmuted.1);
    assert_eq!(
        unmuted.1.replacen(line, "", 1),
        plain.1,
        "the rest of stderr"
    );
    assert!(
        audio(&unmuted.2) != audio(&dolby.2),
        "the splice is not muted"
    );
    assert!(
        audio(&unmuted.2) == audio(&plain.2),
        "the splice is the standard's"
    );
    let report = unmuted
        .2
        .iter()
        .find(|f| f.0 == "out.loss.json")
        .expect("a loss report");
    let report: Value = serde_json::from_slice(&report.1).unwrap();
    assert_eq!(
        report["policy"],
        serde_json::json!({
            "joc_compat": "dolby-unmuted",
            "first_frame": "own-matrix",
            "splice": "reset-ramp",
            "gap": "reset-ramp",
        })
    );
    let nothing = "joc compat: dolby-unmuted changes nothing here: it applies to the JOC \
                   objects of an E-AC-3 stream with --format damf or adm, or with --render\n";
    let wav = compat_decode(&out, &once, "wav", &[]);
    let wav_unmuted = compat_decode(&out, &once, "wav", &["--joc-compat", "dolby-unmuted"]);
    assert_eq!(
        wav_unmuted.1.matches(nothing).count(),
        1,
        "{}",
        wav_unmuted.1
    );
    assert_eq!(wav_unmuted.1.replacen(nothing, "", 1), wav.1);
    assert_eq!(wav_unmuted.2, wav.2, "a decode to channels is unchanged");
    std::fs::remove_dir_all(&work).unwrap();
}

/// `--joc-compat dolby` and `--aht-coupling-fill dolby` together: each says
/// its line once, and on a stream without a coupling channel coded with the
/// hybrid transform the files are those of `--joc-compat dolby` alone.
#[test]
fn joc_compat_and_the_aht_coupling_fill_are_taken_together() {
    let work = temp("compat-fill");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    for format in ["damf", "adm", "wav"] {
        let compat = ["--joc-compat", "dolby"];
        let both = ["--joc-compat", "dolby", "--aht-coupling-fill", "dolby"];
        let alone = compat_decode(&out, &spliced, format, &compat);
        let both = compat_decode(&out, &spliced, format, &both);
        assert_eq!(alone.0, Some(0), "{format}: {}", alone.1);
        assert_eq!(both.0, alone.0, "{format}: {}", both.1);
        for says in ["joc compat: dolby", "aht coupling fill: dolby"] {
            assert_eq!(both.1.matches(says).count(), 1, "{format}: {}", both.1);
        }
        assert!(both.2 == alone.2, "{format}: the files differ");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// Decision L14 of round 8: `--joc-compat dolby` is not refused where it has
/// nothing to act on -- a TrueHD stream, a decode to samples -- so that one
/// command line serves a batch of streams. It says so in one line on stderr
/// and changes nothing else: the exit code, the rest of stderr and every
/// file are those of the decode without it.
#[test]
fn joc_compat_dolby_with_nothing_to_act_on_says_so_and_changes_nothing() {
    let work = temp("compat-nothing");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let line = "joc compat: dolby changes nothing here: it applies to the JOC objects of an \
                E-AC-3 stream with --format damf or adm, or with --render\n";
    // `--json`: a decode to samples read as the stream arrives
    for (name, format, flags) in [
        ("authored-scene.mlp", "damf", &[][..]),
        ("authored-scene.mlp", "wav", &[]),
        ("authored-scene.ec3", "wav", &[]),
        ("authored-scene.ec3", "pcm", &[]),
        ("authored-scene.ec3", "wav", &["--json"]),
    ] {
        let file = fixture(name);
        let plain = compat_decode(&out, &file, format, flags);
        let dolby = compat_decode(
            &out,
            &file,
            format,
            &[flags, &["--joc-compat", "dolby"][..]].concat(),
        );
        let what = format!("{name} --format {format} {flags:?}");
        assert_eq!(dolby.0, plain.0, "{what}: the exit code: {}", dolby.1);
        assert_eq!(dolby.1.matches(line).count(), 1, "{what}: {}", dolby.1);
        assert_eq!(dolby.1.replacen(line, "", 1), plain.1, "{what}: the rest");
        assert!(!dolby.1.contains("was measured to behave"));
        assert_eq!(dolby.2, plain.2, "{what}: the files");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// Finding B3 of the round 8 review: what `--joc-compat dolby` says is said
/// only once every refusal of the command line and the check of the first
/// frame's JOC payload have passed, so that a run that is refused says
/// nothing of a mode it never ran. A decode to samples given an object
/// option, and an AC-3 stream without JOC to an object output: each ends on
/// its error alone.
#[test]
fn joc_compat_dolby_says_nothing_before_a_refusal() {
    let work = temp("compat-refused");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let no_joc = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures")
        .join("ac3-20-coupled.ac3");
    for (file, format, flags, error) in [
        (
            fixture("authored-scene.ec3"),
            "wav",
            &["--fps", "24"][..],
            "apply to --format damf or adm",
        ),
        (
            fixture("authored-scene.mlp"),
            "pcm",
            &["--fps", "24"][..],
            "apply to --format damf or adm",
        ),
        (
            no_joc,
            "damf",
            &[][..],
            "the first frame carries no JOC payload",
        ),
    ] {
        let what = format!("{} --format {format} {flags:?}", file.display());
        let flags = [flags, &["--joc-compat", "dolby"][..]].concat();
        let (code, err, _) = compat_decode(&out, &file, format, &flags);
        assert_eq!(code, Some(2), "{what}: {err}");
        assert!(err.contains(error), "{what}: {err}");
        assert!(!err.contains("joc compat"), "{what}: {err}");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// Finding F3 of the round 8 review: nor is anything said of the mode where
/// the decode refuses once it has read what the stream is -- an option the
/// codec has no use for on a decode read as it arrives, every programme of a
/// TrueHD stream, every presentation of an E-AC-3 one, a TrueHD stream
/// without an object presentation, a file that holds no stream -- or where
/// the object output cannot be made. Each ends as the run without the flag
/// does, on its error alone and with the same exit code.
#[test]
fn joc_compat_dolby_says_nothing_before_the_decode_refuses() {
    let work = temp("compat-decode-refused");
    let empty = work.join("empty.mlp");
    std::fs::write(&empty, b"").unwrap();
    let out = work.join("out");
    // the ADM file of `taken` would be `taken.wav`, a directory
    let taken = work.join("taken");
    std::fs::create_dir_all(work.join("taken.wav")).unwrap();
    let (ec3, mlp) = (fixture("authored-scene.ec3"), fixture("authored-scene.mlp"));
    let no_objects = fixture("mlp-51-96k.mlp");
    let cases: [(&Path, &[&str], &Path, &str); 7] = [
        (
            &ec3,
            &["--format", "wav", "--json", "--keep-duplicates"],
            &out,
            "--keep-duplicates keeps",
        ),
        (
            &mlp,
            &["--format", "wav", "--json", "--core-only"],
            &out,
            "do not apply to a TrueHD stream",
        ),
        (
            &mlp,
            &["--format", "wav", "--programme", "all"],
            &out,
            "--programme all decodes every programme",
        ),
        (
            &ec3,
            &["--format", "wav", "-p", "all", "--json"],
            &out,
            "--presentation names one of the presentations",
        ),
        (
            &no_objects,
            &["--format", "damf"],
            &out,
            "no 16-channel presentation",
        ),
        (
            &empty,
            &["--format", "wav"],
            &out,
            "no TrueHD access unit or E-AC-3 syncframe",
        ),
        (&ec3, &["--format", "adm"], &taken, "error: "),
    ];
    for (file, flags, base, error) in cases {
        let what = format!("{} {flags:?}", file.display());
        let run = |compat: &[&str]| {
            let ran = Command::new(env!("CARGO_BIN_EXE_oadec"))
                .args(["decode", file.to_str().unwrap()])
                .args(flags)
                .args(compat)
                .arg("-o")
                .arg(base)
                .output()
                .expect("run oadec");
            (ran.status.code(), stderr(&ran))
        };
        let plain = run(&[]);
        let dolby = run(&["--joc-compat", "dolby"]);
        assert_eq!(dolby.0, Some(2), "{what}: {}", dolby.1);
        assert!(dolby.1.contains(error), "{what}: {}", dolby.1);
        assert!(!dolby.1.contains("joc compat"), "{what}: {}", dolby.1);
        assert_eq!(dolby, plain, "{what}: as without the flag");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// Finding B5 of the round 8 review: `--joc-tap` beside `--joc-compat`
/// dumps the decode of the mode asked for, and the dump names its rules.
#[test]
fn joc_compat_reaches_the_tap() {
    let work = temp("compat-tap");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spliced = joc_spliced(&work);
    for (mode, rules) in [
        ("standard", ["printed", "reset-ramp", "ignore"]),
        ("dolby", ["own-matrix", "mute-keep-own", "reset-ramp"]),
        ("dolby-unmuted", ["own-matrix", "reset-ramp", "reset-ramp"]),
    ] {
        let dump = work.join(format!("dump-{mode}"));
        let (code, err, _) = compat_decode(
            &out,
            &spliced,
            "damf",
            &["--joc-compat", mode, "--joc-tap", dump.to_str().unwrap()],
        );
        assert_eq!(code, Some(0), "{mode}: {err}");
        let index: Value =
            serde_json::from_slice(&std::fs::read(dump.join("index.json")).unwrap()).unwrap();
        assert_eq!(
            ["first_frame", "splice", "gap"].map(|key| index[key].clone()),
            rules.map(Value::from),
            "{mode}"
        );
        assert_eq!(index["splices"], 1, "{mode}");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

/// A tap of a stream that begins with channels alone is refused, unless they
/// are asked for, and asked for without a tap they are a wrong command.
#[test]
fn r21_p10_a_tap_begins_with_channels_where_it_is_asked_to() {
    let work = temp("tap-leading");
    let read = |name: &str| std::fs::read(fixture("../../../oadec-eac3/tests/fixtures").join(name));
    let mut bytes = read("eac3-51-hybrid-coupled.ec3").unwrap();
    let ahead = bytes.len() / FrameHeader::parse(&bytes).unwrap().frame_bytes;
    bytes.extend(read("joc-512-tones.ec3").unwrap());
    let stream = work.join("stream.ec3");
    std::fs::write(&stream, bytes).unwrap();
    let dump = work.join("dump");
    let tap = ["--joc-tap", dump.to_str().unwrap()];
    let run = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", stream.to_str().unwrap(), "--format", "damf"])
            .args(flags)
            .arg("-o")
            .arg(work.join("out"))
            .output()
            .expect("run oadec");
        (out.status.code(), stderr(&out))
    };
    let (code, err) = run(&tap);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("carries no JOC payload"), "{err}");
    assert!(!dump.exists());
    // the set has no place for the channels, and says so
    let (code, err) = run(&[&tap[..], &["--joc-tap-leading-channels"]].concat());
    assert_eq!(code, Some(7), "{err}");
    let index = std::fs::read(dump.join("index.json")).unwrap();
    let index: Value = serde_json::from_slice(&index).unwrap();
    assert_eq!(index["frames_before_objects"], ahead);
    let (code, err) = run(&["--joc-tap-leading-channels"]);
    assert_eq!(code, Some(2), "{err}");
    std::fs::remove_dir_all(&work).unwrap();
}

/// `oadec au` on an AC-3 stream prints one frame field by field and what it
/// breaks under the rule verify files it under. Frame 1 of the AC-3 fixture
/// is given a `dialnorm` of 0, which clause 4.4.2.8 of TS 102 366 reserves;
/// frame 0 is left as it is. A frame past the end is refused (exit 2).
#[test]
fn au_prints_a_frame_of_an_ac3_stream_and_what_it_breaks() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3");
    let mut stream = std::fs::read(path).expect("the fixture");
    let first = FrameHeader::parse(&stream).expect("a frame").frame_bytes;
    let second = FrameHeader::parse(&stream[first..])
        .expect("a frame")
        .frame_bytes;
    // bsid, bsmod, acmod 2/0, dsurmod and lfeon come before it
    let bit = 8 * first + 40 + 5 + 3 + 3 + 2 + 1;
    put_bits(&mut stream, bit, 5, 0);
    oadec_eac3::repair::fix_crcs(&mut stream[first..first + second]).expect("a whole frame");
    let dir = temp("au");
    let file = dir.join("dialnorm.ac3");
    std::fs::write(&file, &stream).unwrap();
    let name = file.to_str().unwrap();

    let untouched = oadec(&["au", "--index", "0", name]);
    assert_eq!(untouched.status.code(), Some(0), "{}", stderr(&untouched));
    let text = String::from_utf8_lossy(&untouched.stdout);
    assert!(text.starts_with("Frame:             0 at byte 0"), "{text}");
    assert!(
        text.contains("Syncframe:         AC-3 ac3 substream 0"),
        "{text}"
    );
    assert!(text.contains("  breaches:        none"), "{text}");

    let broken = oadec(&["au", "--index", "1", "--json", name]);
    assert_eq!(broken.status.code(), Some(0), "{}", stderr(&broken));
    let v: Value = serde_json::from_slice(&broken.stdout).expect("JSON");
    assert_eq!(v["offset"], first);
    let syncframe = &v["syncframes"][0];
    assert_eq!(syncframe["bsi"]["dialnorm"], 0);
    assert_eq!(syncframe["crc_ok"], true);
    assert_eq!(syncframe["audio_blocks"].as_array().map(Vec::len), Some(6));
    assert_eq!(syncframe["breaches"][0]["rule"], "bsi.dialnorm_reserved");
    assert_eq!(syncframe["breaches"][0]["severity"], "warning");

    let past = oadec(&["au", "--index", "100000", name]);
    assert_eq!(past.status.code(), Some(2));
    assert!(
        stderr(&past).contains("there is no frame 100000"),
        "{}",
        stderr(&past)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `samplePos` of every event of a DAMF that `oadec` made of `file`, as
/// (object ID, sample), the initial state at sample 0 left out.
fn damf_event_times(dir: &Path, file: &Path) -> Vec<(u64, u64)> {
    let (code, err, made) = compat_decode(dir, file, "damf", &[]);
    assert_eq!(code, Some(0), "{err}");
    let metadata = made
        .iter()
        .find(|f| f.0.ends_with(".atmos.metadata"))
        .expect("the DAMF metadata");
    let text = String::from_utf8(metadata.1.clone()).unwrap();
    let mut id = None;
    let mut times = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("- ID:") {
            id = Some(v.trim().parse::<u64>().unwrap());
        } else if let Some(v) = line.strip_prefix("samplePos:") {
            let at = v.trim().parse::<u64>().unwrap();
            if at > 0 {
                times.push((id.expect("an event has an ID"), at));
            }
        }
    }
    times
}

/// The fixture's two encodes come from one DAMF and one encoder, which puts
/// every update at the first sample of a frame. An event of the E-AC-3 JOC
/// stream is `smploffst` samples past the first sample of its syncframe
/// (TS 102 366 clause H.2.2.3.2, TS 103 420 clause 5.3.2), with no decoder
/// delay taken off, so it falls on a multiple of 1 536, and where the TrueHD
/// encode updates at the same time the two decodes say the same sample.
#[test]
fn joc_events_are_on_the_timeline_of_the_frames_as_truehd_says_it() {
    let work = temp("joc-event-times");
    let out = work.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let joc = damf_event_times(&out, &fixture("authored-scene.ec3"));
    let thd = damf_event_times(&out, &fixture("authored-scene.mlp"));
    assert!(joc.len() >= 10, "{joc:?}");
    for (id, at) in &joc {
        assert_eq!(at % 1536, 0, "object {id}: event at {at}");
    }
    let thd_times: std::collections::BTreeSet<u64> = thd.iter().map(|e| e.1).collect();
    let shared = joc.iter().filter(|e| thd_times.contains(&e.1)).count();
    assert!(
        shared * 2 >= joc.len(),
        "{shared} of {} JOC event times are TrueHD's too: {joc:?} {thd:?}",
        joc.len()
    );
    std::fs::remove_dir_all(&work).unwrap();
}

/// The full enhanced coupling reading holds a frame back for the first block
/// of the next. A block of another layout is not that neighbour: each side of
/// a change of layout decodes to the samples it has alone.
#[test]
fn r18_p1_enhanced_coupling_does_not_reach_over_a_change_of_layout() {
    let dir = temp("ecpl-layout");
    let stereo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3");
    let mut joined = Vec::new();
    let mut alone = Vec::new();
    let decode = |stream: &[u8], tag: &str| {
        let (file, out) = (dir.join(format!("{tag}.ec3")), dir.join(tag));
        std::fs::write(&file, stream).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let ran = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "--ecpl-spec",
            "--on-layout-change",
            "split",
            "--format",
            "pcm",
            "-o",
            out.join("x.pcm").to_str().unwrap(),
        ]);
        // 7: the stereo frames carry no object metadata for the others' objects
        let code = ran.status.code();
        assert!(matches!(code, Some(0 | 7)), "{tag}: {}", stderr(&ran));
        let mut parts: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| std::fs::read(e.unwrap().path()).unwrap())
            .collect();
        parts.sort();
        parts
    };
    for (n, source) in [fixture("authored-scene.ec3"), stereo].iter().enumerate() {
        let coupled = dir.join(format!("coupled{n}.ec3"));
        let ran = oadec(&[
            "eac3-ecpl-inject",
            source.to_str().unwrap(),
            "-o",
            coupled.to_str().unwrap(),
        ]);
        assert!(ran.status.success(), "{}", stderr(&ran));
        let bytes = std::fs::read(&coupled).unwrap();
        let mut end = 0;
        for _ in 0..4 {
            end += FrameHeader::parse(&bytes[end..]).unwrap().frame_bytes;
        }
        joined.extend_from_slice(&bytes[..end]);
        alone.extend(decode(&bytes[..end], &format!("alone{n}")));
    }
    alone.sort();
    assert_eq!(alone.len(), 2);
    assert!(decode(&joined, "joined") == alone);
    let _ = std::fs::remove_dir_all(&dir);
}
