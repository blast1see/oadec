//! `decode --format damf --trim-mode stream` (round 8, opt-in; the default
//! since round 10, `--trim-mode none` the output of 0.12.0): the trim
//! configurations a stream declares, written in the `.atmos` header. Neither
//! committed encode of the authored scene declares any (the E-AC-3 one has a
//! trim element of `global_trim_mode` 0 in every payload, the TrueHD one no
//! trim element), so on both the set is the one written without the option,
//! byte for byte. An E-AC-3 stream that declares a set is made here: the
//! JOC fixture of `oadec-eac3` with the trim element of its payloads made
//! one of `global_trim_mode` 2 (the carrier of `oadec-engine`'s test support
//! puts the payloads back). A TrueHD stream that declares a set is the
//! committed `trims/authored-scene-trims.thd`, which Dolby's TrueHD encoder made
//! from a master with a `trimMode` block (round 10, fixtures README). What is
//! written of a set is held field by field
//! by the known answers of `oadec-spatial` (`r8_metadata.rs`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::frame::{Frame, Noise, Options as FrameOptions};
use oadec_eac3::{FrameHeader, StreamType};
use oadec_emdf::oamd::Oamd;
use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};

#[allow(dead_code, reason = "the carrier uses a part of it")]
#[path = "../../oadec-engine/tests/support/bits.rs"]
mod bits;
#[allow(dead_code, reason = "a part of the carrier is used here")]
#[path = "../../oadec-engine/tests/support/carrier.rs"]
mod carrier;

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
    let dir = std::env::temp_dir().join(format!("oadec-cli-trim-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A DAMF set of `input` named `tag`, with `extra` arguments: the `.atmos`
/// header with the name taken out, the `.atmos.metadata` events, the CAF
/// audio, and stderr.
fn damf(dir: &Path, input: &Path, tag: &str, extra: &[&str]) -> (String, Vec<u8>, Vec<u8>, String) {
    let base = dir.join(tag);
    let mut args = vec![
        "decode",
        input.to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        base.to_str().unwrap(),
    ];
    args.extend(extra);
    let o = oadec(&args);
    assert!(o.status.success(), "{}", stderr(&o));
    let read = |ext: &str| std::fs::read(dir.join(format!("{tag}.{ext}"))).unwrap();
    let atmos = String::from_utf8(read("atmos"))
        .unwrap()
        .replace(&format!("{tag}.atmos"), "NAME.atmos");
    (
        atmos,
        read("atmos.metadata"),
        read("atmos.audio"),
        stderr(&o),
    )
}

// ---------------------------------------------------------------------------
// An E-AC-3 stream that declares a set of trim configurations.

/// The payload of `id` the metadata substream of every frame group of
/// `stream` carries, as `carrier::joc_payloads` reads the JOC one.
fn payloads_of(stream: &[u8], id: u32) -> Vec<Vec<u8>> {
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let h = FrameHeader::parse(&stream[at..]).expect("a syncframe");
        if h.stream_type == StreamType::Dependent {
            *groups.last_mut().expect("an independent frame first") = (at, h.frame_bytes);
        } else {
            groups.push((at, h.frame_bytes));
        }
        at += h.frame_bytes;
    }
    groups
        .iter()
        .map(|&(at, len)| {
            let parsed = Frame::parse(
                &stream[at..at + len],
                &mut Noise::default(),
                FrameOptions::default(),
            )
            .expect("a frame");
            let data = oadec_emdf::container::joined(&parsed.skip_fields);
            oadec_emdf::container::candidates(&data)
                .filter_map(|(_, c)| c.ok())
                .flat_map(|(c, _)| c.payloads)
                .find(|p| p.id == id)
                .expect("the payload")
                .data
        })
        .collect()
}

fn bits_of(bytes: &[u8]) -> Vec<bool> {
    bytes
        .iter()
        .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1 == 1))
        .collect()
}

fn push(bits: &mut Vec<bool>, n: usize, value: u64) {
    assert!(value < (1 << n), "{value} in {n} bits");
    bits.extend((0..n).rev().map(|i| (value >> i) & 1 == 1));
}

fn bytes_of(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0u8, |a, (i, &bit)| a | (u8::from(bit) << (7 - i)))
        })
        .collect()
}

/// `trim_element()` (ETSI TS 103 420 V1.2.1 clause 5.5.12) of `warp_mode`
/// `warp`: the two reserved bits 0, `global_trim_mode` 2, configuration 0
/// (`NoSurroundsNoHeights`) with `trim_balance_presence[]` 0b00010 (the
/// surround trim alone, table 34) and `trim_surround` code 6 (-3 dB, table
/// 36), the other eight `b_default_trim`; `b_disable_trim_per_obj` 0.
fn custom_trim(warp: u8) -> Vec<bool> {
    surround_trim(warp, 0, 6)
}

/// `trim_element()` of `warp_mode` `warp` and `global_trim_mode` 2 whose
/// configuration `config` gives `trim_surround` code `code` alone (table
/// 36), the other eight `b_default_trim`; `b_disable_trim_per_obj` 0.
fn surround_trim(warp: u8, config: usize, code: u64) -> Vec<bool> {
    let mut b = Vec::new();
    push(&mut b, 2, u64::from(warp)); // warp_mode
    push(&mut b, 2, 0); // reserved
    push(&mut b, 2, 2); // global_trim_mode: custom
    for k in 0..9 {
        if k == config {
            push(&mut b, 1, 0); // b_default_trim
            push(&mut b, 1, 0); // b_disable_trim
            push(&mut b, 5, 0b00010); // trim_balance_presence[]
            push(&mut b, 4, code); // trim_surround
        } else {
            push(&mut b, 1, 1); // b_default_trim
        }
    }
    push(&mut b, 1, 0); // b_disable_trim_per_obj
    b
}

/// `variable_bits(4)`, the coding of `oa_element_size_bits` (clause
/// 5.5.4), at `at`: the value and where it ends.
fn variable_bits(bits: &[bool], mut at: usize) -> (usize, usize) {
    let mut value = 0;
    loop {
        let group = bits[at..at + 4]
            .iter()
            .fold(0, |a, &bit| (a << 1) | usize::from(bit));
        value += group;
        let more = bits[at + 4];
        at += 5;
        if !more {
            return (value, at);
        }
        value = (value + 1) << 4;
    }
}

/// The bits of `variable_bits(4)` for `value`, the fewest groups.
fn variable_bits_len(value: usize) -> usize {
    let (mut groups, mut low, mut span) = (1, 0, 16);
    while value >= low + span {
        low += span;
        span <<= 4;
        groups += 1;
    }
    groups * 5
}

/// `payload` with its trim element replaced by [`custom_trim`] of warp mode
/// `warp`, or of the same warp mode, every other bit as it was.
fn with_custom_trim(payload: &[u8], warp: Option<u8>) -> Vec<u8> {
    with_trim(payload, Some(&|own| custom_trim(warp.unwrap_or(own))))
}

/// `payload` with its trim element replaced by the element body `trim`
/// writes for the payload's `warp_mode`, or taken out with `None`
/// (`oa_element_count_bits` one less), every other bit as it was. Clause 5.5.4 frames an element
/// with `oa_element_id_idx` (4 bits) and `oa_element_size_bits`
/// (`variable_bits(4)`), and the size counts the bits after it: the
/// alternate id when the payload has them, `b_discard_unknown_element` and
/// the body. The elements' sizes and the trailing padding are what the
/// parser read; where the first element begins is the payload less them,
/// and each element's id and size are read back there to show it.
fn with_trim(payload: &[u8], trim: Option<&dyn Fn(u8) -> Vec<bool>>) -> Vec<u8> {
    let parsed = Oamd::parse(payload).expect("an OAMD payload");
    let bits = bits_of(payload);
    let framing = |size: usize| 4 + variable_bits_len(size - 1);
    let elements: usize = parsed
        .elements
        .iter()
        .map(|e| framing(e.size_bytes) + 8 * e.size_bytes)
        .sum();
    let mut at = bits.len() - parsed.padding_bits - elements;
    let mut out = bits[..at].to_vec();
    if trim.is_none() {
        // oa_element_count_bits, the 4 bits before the first element
        let n = parsed.elements.len();
        assert!(n < 15, "a count of one group");
        assert!(
            parsed.trim_element().is_some(),
            "a trim element to take out"
        );
        let count = out.len() - 4;
        out.truncate(count);
        push(&mut out, 4, n as u64 - 1);
    }
    let alternate = if parsed.alternate_object_data_present {
        4
    } else {
        0
    };
    for e in &parsed.elements {
        let id = bits[at..at + 4]
            .iter()
            .fold(0u8, |a, &bit| (a << 1) | u8::from(bit));
        let (size, inside) = variable_bits(&bits, at + 4);
        assert_eq!((id, size + 1), (e.id, e.size_bytes), "the element at {at}");
        let end = inside + 8 * e.size_bytes;
        if e.id == 2 && trim.is_none() {
            // taken out
        } else if let (2, Some(trim)) = (e.id, trim) {
            let body = trim(parsed.trim_element().expect("a trim element").warp_mode);
            let inner = alternate + 1 + body.len();
            let size = inner.div_ceil(8);
            assert!(size <= 16, "one group of oa_element_size_bits");
            push(&mut out, 4, 2); // oa_element_id_idx: trim
            push(&mut out, 4, size as u64 - 1); // oa_element_size_bits
            push(&mut out, 1, 0); // b_read_more
            // the alternate id and b_discard_unknown_element as they were
            out.extend_from_slice(&bits[inside..inside + alternate + 1]);
            out.extend(body);
            out.resize(out.len() + size * 8 - inner, false);
        } else {
            out.extend_from_slice(&bits[at..end]);
        }
        at = end;
    }
    bytes_of(&out)
}

/// The JOC fixture of `oadec-eac3` (16 objects, a trim element of
/// `global_trim_mode` 0 in every payload) with [`custom_trim`] in every
/// payload, the JOC payloads as they were; of warp mode `warp`, or of the
/// fixture's.
fn custom_trim_stream(warp: Option<u8>) -> Vec<u8> {
    let stream = rewritten(|p| with_custom_trim(p, warp));
    for p in payloads_of(&stream, PAYLOAD_ID_OAMD) {
        let t = Oamd::parse(&p).expect("the payload parses");
        let t = t.trim_element().expect("a trim element");
        assert_eq!(t.global_trim_mode, 2);
        assert_eq!(t.configs[0].surround_db, Some(-3.0));
        assert!(t.configs[1..].iter().all(|c| c.default_trim));
    }
    stream
}

/// The JOC fixture of `oadec-eac3` with no trim element in its payloads: a
/// stream that declares no warp mode.
fn trimless_stream() -> Vec<u8> {
    let stream = rewritten(|p| with_trim(p, None));
    for p in payloads_of(&stream, PAYLOAD_ID_OAMD) {
        let parsed = Oamd::parse(&p).expect("the payload parses");
        assert!(parsed.trim_element().is_none());
    }
    stream
}

/// The JOC fixture of `oadec-eac3` with `f` of each OAMD payload, the JOC
/// payloads as they were.
fn rewritten(f: impl Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let stream = carrier::fixture(carrier::FIXTURE_512);
    let oamd = payloads_of(&stream, PAYLOAD_ID_OAMD);
    let joc = payloads_of(&stream, PAYLOAD_ID_JOC);
    assert_eq!(oamd.len(), joc.len());
    let custom: Vec<Vec<u8>> = oamd.iter().map(|p| f(p)).collect();
    for p in &custom {
        let parsed = Oamd::parse(p).expect("the payload parses");
        assert!(parsed.elements.iter().all(|e| e.size_ok && e.padding_zero));
    }
    carrier::with_containers(&stream, |g| {
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &custom[g]),
            (PAYLOAD_ID_JOC, &joc[g]),
        ]))
    })
    .expect("the payloads go back")
}

/// The loss report's count of `kind`, 0 when it has none.
fn lost(report: &Path, kind: &str) -> u64 {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(report).unwrap()).unwrap();
    v["losses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["kind"] == kind)
        .map_or(0, |l| l["count"].as_u64().unwrap())
}

/// An E-AC-3 stream whose payloads declare a set (round 8, review B1 and
/// B3): with `--trim-mode stream`, and since round 10 without the option,
/// the set's header carries it, a `trimMode` block with configuration 0's
/// surround trim, and the ledger counts nothing of it; with `--trim-mode
/// none` the set is the one 0.12.0 wrote, with no block and the
/// configurations counted as dropped, once. The rest of the header, the
/// metadata and the audio are the same.
#[test]
fn trim_mode_stream_writes_the_set_an_eac3_stream_declares() {
    let dir = temp("eac3");
    let input = dir.join("custom-trim.ec3");
    std::fs::write(&input, custom_trim_stream(None)).unwrap();
    let report = |tag: &str| dir.join(format!("{tag}.loss.json"));
    let plain_report = report("plain");
    let kept_report = report("kept");
    let default_report = report("default");
    let (atmos, metadata, audio, _) = damf(
        &dir,
        &input,
        "plain",
        &[
            "--trim-mode",
            "none",
            "--loss-report",
            plain_report.to_str().unwrap(),
        ],
    );
    let (kept, kept_metadata, kept_audio, err) = damf(
        &dir,
        &input,
        "kept",
        &[
            "--trim-mode",
            "stream",
            "--loss-report",
            kept_report.to_str().unwrap(),
        ],
    );
    let block: String = [
        "    trimMode:",
        "      NoSurroundsNoHeights:",
        "        surroundTrim: -3",
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    assert!(!atmos.contains("trimMode"), "{atmos}");
    assert!(kept.contains(&block), "{kept}");
    assert_eq!(kept.replace(&block, ""), atmos);
    assert_eq!(kept_metadata, metadata);
    assert_eq!(kept_audio, audio);
    assert!(!err.contains("trim configurations"), "{err}");
    assert_eq!(lost(&plain_report, "trim-config-dropped"), 1);
    assert_eq!(lost(&kept_report, "trim-config-dropped"), 0);
    let (default, default_metadata, default_audio, err) = damf(
        &dir,
        &input,
        "kept",
        &["--loss-report", default_report.to_str().unwrap()],
    );
    assert_eq!(default, kept, "the default is --trim-mode stream");
    assert_eq!(default_metadata, kept_metadata);
    assert_eq!(default_audio, kept_audio);
    assert!(!err.contains("trim configurations"), "{err}");
    assert_eq!(lost(&default_report, "trim-config-dropped"), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bytes where two files of the same length differ.
fn differing(a: &[u8], b: &[u8]) -> Vec<usize> {
    assert_eq!(a.len(), b.len());
    (0..a.len()).filter(|&i| a[i] != b[i]).collect()
}

/// Round 10: without `--warp-mode` and `--trim-mode` the outputs of an
/// E-AC-3 stream keep what its first payload declares, here warp mode
/// LoRo and a set of trim configurations, and the ledger counts neither as
/// lost; `--warp-mode none --trim-mode none` gives what 0.12.0 wrote, a
/// header without the two and both counted. Nothing else differs: not the
/// rest of the header, not the metadata, not the audio of the DAMF set,
/// and of the ADM BWF file only the warp mode byte of `dbmd` (0x83 LoRo
/// against 0x84, none named).
#[test]
fn the_default_keeps_the_warp_mode_and_the_set_an_eac3_stream_declares() {
    let dir = temp("default");
    let input = dir.join("lo-ro.ec3");
    std::fs::write(&input, custom_trim_stream(Some(3))).unwrap();
    let report = |tag: &str| dir.join(format!("{tag}.loss.json"));
    let (default_report, none_report) = (report("default"), report("none"));
    let (default, metadata, audio, err) = damf(
        &dir,
        &input,
        "x",
        &["--loss-report", default_report.to_str().unwrap()],
    );
    let (none, none_metadata, none_audio, _) = damf(
        &dir,
        &input,
        "x",
        &[
            "--warp-mode",
            "none",
            "--trim-mode",
            "none",
            "--loss-report",
            none_report.to_str().unwrap(),
        ],
    );
    let block: String = [
        "    trimMode:",
        "      NoSurroundsNoHeights:",
        "        surroundTrim: -3",
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    assert!(default.contains("    warpMode: LoRo\n"), "{default}");
    assert!(default.contains(&block), "{default}");
    assert_eq!(
        default
            .replace("    warpMode: LoRo\n", "")
            .replace(&block, ""),
        none
    );
    assert_eq!(metadata, none_metadata);
    assert_eq!(audio, none_audio);
    assert!(!err.contains("warp mode"), "{err}");
    assert!(!err.contains("trim configurations"), "{err}");
    assert_eq!(lost(&default_report, "warp-mode-dropped"), 0);
    assert_eq!(lost(&default_report, "trim-config-dropped"), 0);
    assert_eq!(lost(&none_report, "warp-mode-dropped"), 1);
    assert_eq!(lost(&none_report, "trim-config-dropped"), 1);

    let adm = |tag: &str, extra: &[&str]| {
        let base = dir.join(tag);
        let mut args = vec![
            "decode",
            input.to_str().unwrap(),
            "--format",
            "adm",
            "-o",
            base.to_str().unwrap(),
        ];
        args.extend(extra);
        let o = oadec(&args);
        assert!(o.status.success(), "{}", stderr(&o));
        std::fs::read(dir.join(format!("{tag}.wav"))).unwrap()
    };
    let default = adm("a", &[]);
    let none = adm("a", &["--warp-mode", "none"]);
    // the warp byte of dbmd segment 9, and the checksum closing that segment
    let at = differing(&default, &none);
    assert_eq!(at.len(), 2, "{at:?}");
    assert_eq!((default[at[0]], none[at[0]]), (0x83, 0x84));
    assert_eq!(none[at[1]], default[at[1]].wrapping_sub(1), "{at:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An E-AC-3 stream that declares no warp mode (no trim element): the
/// default writes none and says nothing of it, as 0.12.0 did;
/// `--warp-mode stream` asked writes none and says the stream
/// declares none.
#[test]
fn the_default_of_a_stream_without_a_warp_mode_writes_none_and_says_nothing() {
    let dir = temp("trimless");
    let input = dir.join("trimless.ec3");
    std::fs::write(&input, trimless_stream()).unwrap();
    let (default, _, _, err) = damf(&dir, &input, "plain", &[]);
    assert!(!default.contains("warpMode"), "{default}");
    assert!(!default.contains("trimMode"), "{default}");
    assert!(!err.contains("warp mode"), "{err}");
    let (none, _, _, _) = damf(
        &dir,
        &input,
        "none",
        &["--warp-mode", "none", "--trim-mode", "none"],
    );
    assert_eq!(default, none);
    let (_, _, _, err) = damf(&dir, &input, "asked", &["--warp-mode", "stream"]);
    assert!(err.contains("declares no warp mode"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A TrueHD stream whose payloads declare a set (round 10): Dolby's TrueHD
/// encoder wrote it from a master with this `trimMode` block (fixtures
/// README), and `--trim-mode stream` writes the same block back, from the
/// file and from a pipe alike, and counts nothing of it; with
/// `--trim-mode none` the set has no block and the configurations are
/// counted as dropped, once. Without either option the set is the one
/// `--warp-mode stream --trim-mode stream` writes (round 10, for every
/// codec): the block and the warp mode the stream declares. The rest of the
/// header, the metadata and the audio are the same.
#[test]
fn trim_mode_stream_writes_the_set_a_truehd_stream_declares() {
    let dir = temp("truehd");
    let input = fixture("trims/authored-scene-trims.thd");
    let report = |tag: &str| dir.join(format!("{tag}.loss.json"));
    let plain_report = report("plain");
    let kept_report = report("kept");
    let default_report = report("default");
    let (atmos, metadata, audio, _) = damf(
        &dir,
        &input,
        "plain",
        &[
            "--warp-mode",
            "none",
            "--trim-mode",
            "none",
            "--loss-report",
            plain_report.to_str().unwrap(),
        ],
    );
    let (kept, kept_metadata, kept_audio, err) = damf(
        &dir,
        &input,
        "kept",
        &[
            "--warp-mode",
            "none",
            "--trim-mode",
            "stream",
            "--loss-report",
            kept_report.to_str().unwrap(),
        ],
    );
    let block: String = [
        "    trimMode:",
        "      NoSurroundsNoHeights:",
        "        centerTrim: -3",
        "        surroundTrim: -4.5",
        "        heightTrim: -6",
        "        frontBackBalanceOverheadFloor: 0.5",
        "        frontBackBalanceListener: -0.25",
        "      SomeSurroundsNoHeights:",
        "        autoTrim: false",
        "      ManySurroundsSomeHeights:",
        "        surroundTrim: -3",
        "        heightTrim: -6",
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    assert!(!atmos.contains("trimMode"), "{atmos}");
    assert!(kept.contains(&block), "{kept}");
    assert_eq!(kept.replace(&block, ""), atmos);
    assert_eq!(kept_metadata, metadata);
    assert_eq!(kept_audio, audio);
    assert!(!err.contains("trim configurations"), "{err}");
    assert_eq!(lost(&plain_report, "trim-config-dropped"), 1);
    assert_eq!(lost(&kept_report, "trim-config-dropped"), 0);

    let (default, default_metadata, default_audio, err) = damf(
        &dir,
        &input,
        "default",
        &["--loss-report", default_report.to_str().unwrap()],
    );
    let (both, _, _, _) = damf(
        &dir,
        &input,
        "both",
        &["--warp-mode", "stream", "--trim-mode", "stream"],
    );
    assert_eq!(default, both, "the default is the stream's, of TrueHD too");
    let warp: Vec<&str> = default
        .lines()
        .filter(|l| l.starts_with("    warpMode: "))
        .collect();
    assert_eq!(warp.len(), 1, "{default}");
    assert_eq!(default.replace(&format!("{}\n", warp[0]), ""), kept);
    assert_eq!(default_metadata, metadata);
    assert_eq!(default_audio, audio);
    assert!(!err.contains("trim configurations"), "{err}");
    assert!(!err.contains("warp mode"), "{err}");
    assert_eq!(lost(&default_report, "trim-config-dropped"), 0);
    assert_eq!(lost(&default_report, "warp-mode-dropped"), 0);

    let base = dir.join("piped");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args([
            "decode",
            "-",
            "--format",
            "damf",
            "-o",
            base.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let bytes = std::fs::read(&input).unwrap();
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(&bytes).unwrap();
    drop(stdin);
    let piped = child.wait_with_output().expect("oadec ends");
    assert!(piped.status.success(), "{}", stderr(&piped));
    let read = |ext: &str| std::fs::read(dir.join(format!("piped.{ext}"))).unwrap();
    let piped_atmos = String::from_utf8(read("atmos"))
        .unwrap()
        .replace("piped.atmos", "NAME.atmos");
    assert_eq!(piped_atmos, default);
    assert_eq!(read("atmos.metadata"), kept_metadata);
    assert_eq!(read("atmos.audio"), kept_audio);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// On a stream that declares no configurations the option changes nothing
/// in the set, and says nothing: of an E-AC-3 stream, and since round 10 of
/// a TrueHD one, whose first whole payload is read for them.
#[test]
fn trim_mode_stream_leaves_a_set_without_declared_configurations_as_it_was() {
    let dir = temp("same");
    for name in ["authored-scene.ec3", "authored-scene.mlp"] {
        let input = fixture(name);
        let (atmos, metadata, audio, _) = damf(&dir, &input, "plain", &[]);
        let (kept, kept_metadata, kept_audio, err) =
            damf(&dir, &input, "kept", &["--trim-mode", "stream"]);
        assert!(!kept.contains("trimMode"), "{name}: {kept}");
        assert_eq!(kept, atmos, "{name}");
        assert_eq!(kept_metadata, metadata, "{name}");
        assert_eq!(kept_audio, audio, "{name}");
        assert!(!err.contains("trim configurations"), "{name}: {err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--trim-mode` writes into the header of a DAMF set: an ADM BWF file and
/// a sample output have no place for it and are refused, as is a decode of
/// every presentation.
#[test]
fn trim_mode_is_refused_where_there_is_no_damf_header() {
    let dir = temp("refused");
    let out = dir.join("x");
    let out = out.to_str().unwrap();
    for (name, format) in [
        ("authored-scene.ec3", "adm"),
        ("authored-scene.mlp", "adm"),
        ("authored-scene.ec3", "wav"),
        ("authored-scene.mlp", "pcm"),
    ] {
        let input = fixture(name);
        let o = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--format",
            format,
            "-o",
            out,
            "--trim-mode",
            "stream",
        ]);
        assert!(!o.status.success(), "{name} {format}");
        assert!(
            stderr(&o).contains("--trim-mode"),
            "{name} {format}: {}",
            stderr(&o)
        );
    }
    let input = fixture("authored-scene.mlp");
    let o = oadec(&[
        "decode",
        input.to_str().unwrap(),
        "-p",
        "all",
        "-o",
        out,
        "--trim-mode",
        "stream",
    ]);
    assert!(!o.status.success(), "{}", stderr(&o));
    assert!(
        !dir.read_dir().unwrap().any(|_| true),
        "nothing written by a refused decode"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A decode of every programme writes samples, and takes none of the
/// options of an object output (round 8, review B3): `--trim-mode` is
/// refused before anything is written.
#[test]
fn trim_mode_is_refused_with_every_programme() {
    let dir = temp("programmes");
    let out = dir.join("x");
    let input = fixture("authored-scene.ec3");
    let o = oadec(&[
        "decode",
        input.to_str().unwrap(),
        "--programme",
        "all",
        "--format",
        "wav",
        "-o",
        out.to_str().unwrap(),
        "--trim-mode",
        "stream",
    ]);
    assert!(!o.status.success(), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("none of the options of an object output"),
        "{}",
        stderr(&o)
    );
    assert!(
        !dir.read_dir().unwrap().any(|_| true),
        "nothing written by a refused decode"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A decode to samples that reads its stream as it arrives -- from a pipe,
/// or with a report asked for -- refuses `--trim-mode` before it reads the
/// stream, in the words the decode of a file uses (round 8, review B3).
#[test]
fn trim_mode_is_refused_by_a_streamed_decode_to_samples() {
    let dir = temp("streamed");
    let out = dir.join("x");
    let out = out.to_str().unwrap();
    let input = fixture("authored-scene.ec3");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args([
            "decode",
            "-",
            "--format",
            "wav",
            "-o",
            out,
            "--trim-mode",
            "stream",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let bytes = std::fs::read(&input).unwrap();
    let mut stdin = child.stdin.take().expect("a pipe");
    // refused before the stream is read: the pipe may close under the write
    let _ = stdin.write_all(&bytes);
    drop(stdin);
    let piped = child.wait_with_output().expect("oadec ends");
    let json = oadec(&[
        "decode",
        input.to_str().unwrap(),
        "--format",
        "wav",
        "--json",
        "-o",
        out,
        "--trim-mode",
        "stream",
    ]);
    for o in [&piped, &json] {
        assert!(!o.status.success(), "{}", stderr(o));
        assert!(stderr(o).contains("--trim-mode"), "{}", stderr(o));
    }
    assert!(
        !dir.read_dir().unwrap().any(|_| true),
        "nothing written by a refused decode"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--render` takes the trims a stream carries (round 10): the 5.1 applies
/// them and has lost nothing; the 2.0, trimmed as its 5.1, says that it
/// leaves the stereo configuration's surround trim out, once; the 7.1.4
/// takes configuration 8's, the automatic trim here (none), and says
/// nothing of them.
#[test]
fn a_render_takes_the_trims_of_the_stream() {
    let dir = temp("render");
    let input = dir.join("custom-trim.ec3");
    std::fs::write(&input, custom_trim_stream(None)).unwrap();
    for (layout, says) in [("5.1", false), ("2.0", true), ("7.1.4", false)] {
        let out = dir.join(format!("{layout}.wav"));
        let o = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--render",
            layout,
            "-o",
            out.to_str().unwrap(),
        ]);
        assert!(o.status.success(), "{}", stderr(&o));
        let err = stderr(&o);
        assert!(!err.contains("trim configuration"), "{layout}: {err}");
        let line = err.lines().find(|l| l.contains("the programme's trims"));
        assert_eq!(line.is_some(), says, "{layout}: {err}");
        if let Some(line) = line {
            assert!(
                line.contains("1 of 1 changes")
                    && line.contains("the trims of the stereo configuration"),
                "{line}"
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The frame groups of the JOC fixture, a payload each.
fn frame_groups() -> usize {
    payloads_of(&carrier::fixture(carrier::FIXTURE_512), PAYLOAD_ID_OAMD).len()
}

/// The JOC fixture with the automatic trim in the payloads of its frame
/// groups before `from` and the 5.1's surround trimmed by 9 dB from `from`
/// on.
fn trims_from(from: usize) -> Vec<u8> {
    let stream = carrier::fixture(carrier::FIXTURE_512);
    let oamd = payloads_of(&stream, PAYLOAD_ID_OAMD);
    let joc = payloads_of(&stream, PAYLOAD_ID_JOC);
    // table 36: code 10 is -9 dB
    let nine: Vec<Vec<u8>> = oamd
        .iter()
        .map(|p| with_trim(p, Some(&|warp| surround_trim(warp, 1, 10))))
        .collect();
    carrier::with_containers(&stream, |g| {
        let p = if g >= from { &nine[g] } else { &oamd[g] };
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, p),
            (PAYLOAD_ID_JOC, &joc[g]),
        ]))
    })
    .expect("the payloads go back")
}

/// [`trims_from`] `from`, written as `tag.ec3` in `dir` and rendered to 5.1:
/// its samples, six to a frame.
fn render_51(dir: &Path, tag: &str, from: usize) -> Vec<f32> {
    let input = dir.join(format!("{tag}.ec3"));
    std::fs::write(&input, trims_from(from)).unwrap();
    let out = dir.join(format!("{tag}.pcm"));
    let o = oadec(&[
        "decode",
        input.to_str().unwrap(),
        "--render",
        "5.1",
        "--format",
        "pcm",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    std::fs::read(&out)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// A change of trims part way through a stream reaches every object at the
/// payload that carries it, those that do not move as well (round 10, review
/// B1): the JOC fixture with the automatic trim in its first half and the
/// 5.1's surround trimmed by 9 dB from its second, rendered to 5.1, is the
/// automatic render before the change and the -9 dB render once the objects'
/// ramps after it are over, sample for sample.
#[test]
fn a_change_of_trims_part_way_reaches_every_object() {
    let dir = temp("switch");
    let half = frame_groups() / 2;
    let auto = render_51(&dir, "auto", usize::MAX);
    let all_nine = render_51(&dir, "nine", 0);
    let switched = render_51(&dir, "switched", half);
    assert_eq!(auto.len(), switched.len());
    let frames = auto.len() / 6;
    let (head, tail) = (6 * (frames * 2 / 5), 6 * (frames * 3 / 4));
    let differ = |a: &[f32], b: &[f32]| {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f32, f32::max)
    };
    assert!(
        differ(&auto[tail..], &all_nine[tail..]) > 1e-3,
        "the trims tell"
    );
    assert_eq!(differ(&switched[..head], &auto[..head]), 0.0);
    assert!(
        differ(&switched[tail..], &all_nine[tail..]) < 1e-6,
        "{}",
        differ(&switched[tail..], &all_nine[tail..])
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A change of trims takes effect on the sample where the payload that
/// carries it places the objects (round 10): an E-AC-3 render with the trims
/// changed part way starts its ramp to them on the first sample of that
/// payload's events, as DAMF writes them (every payload's, under
/// `--all-events`). Both are on one timeline: the first sample of the frame
/// and the sample offset of the payload, with no decoder delay (V1). A ramp
/// is at the old gains on its first sample, as an event's is, so the render
/// first differs from the automatic one a sample after it.
#[test]
fn a_change_of_trims_starts_where_its_payload_places_the_objects() {
    let dir = temp("same-sample");
    let groups = frame_groups();
    let half = groups / 2;
    let auto = render_51(&dir, "auto", usize::MAX);
    let switched = render_51(&dir, "switched", half);
    let first = auto
        .chunks(6)
        .zip(switched.chunks(6))
        .position(|(a, b)| a != b)
        .expect("the trims tell");
    let input = dir.join("switched.ec3");
    let (_, metadata, _, _) = damf(&dir, &input, "events", &["--all-events"]);
    let mut starts: Vec<u64> = String::from_utf8(metadata)
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("samplePos: "))
        .map(|v| v.parse().unwrap())
        .collect();
    starts.sort_unstable();
    starts.dedup();
    assert_eq!(starts.len(), groups, "a first sample a payload: {starts:?}");
    assert_eq!(first as u64, starts[half] + 1, "{starts:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
