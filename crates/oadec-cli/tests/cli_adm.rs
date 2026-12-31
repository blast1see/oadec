//! End-to-end checks of `decode --format adm|damf` on the two committed
//! encodes of one authored scene (`tests/fixtures/README.md`). TrueHD and
//! E-AC-3 JOC are checked separately: the paths upstream of the writers are
//! different, and the 2026-09-11 audit asked that neither be inferred from the
//! other. The object outputs must agree with each other track for track,
//! report their losses, and refuse the option combinations the object formats
//! cannot honour.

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

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-adm-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Interleaved 24-bit big-endian samples of a CAF file and its channel count.
fn caf(path: &Path) -> (Vec<i32>, usize) {
    let b = std::fs::read(path).unwrap();
    assert_eq!(&b[..4], b"caff", "{} is not a CAF", path.display());
    let mut at = 8;
    let mut channels = 0usize;
    while at + 12 <= b.len() {
        let kind = &b[at..at + 4];
        let size = i64::from_be_bytes(b[at + 4..at + 12].try_into().unwrap());
        let body = at + 12;
        let len = if size < 0 {
            b.len() - body
        } else {
            size as usize
        };
        if kind == b"desc" {
            channels = u32::from_be_bytes(b[body + 24..body + 28].try_into().unwrap()) as usize;
        } else if kind == b"data" {
            let pcm = &b[body + 4..body + len];
            let out = pcm
                .as_chunks::<3>()
                .0
                .iter()
                .map(|c| {
                    (i32::from(c[0]) << 24 | i32::from(c[1]) << 16 | i32::from(c[2]) << 8) >> 8
                })
                .collect();
            return (out, channels);
        }
        at = body + len;
    }
    panic!("no data chunk in {}", path.display());
}

/// The chunks of a RIFF file by id: (body offset, size).
fn riff_chunks(bytes: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    assert_eq!(&bytes[..4], b"RIFF");
    let mut out = Vec::new();
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        out.push((id, at + 8, size));
        at += 8 + size + (size & 1);
    }
    out
}

/// Interleaved 24-bit little-endian samples of an ADM BWF file, its channel
/// count and its `axml` text.
fn adm(path: &Path) -> (Vec<i32>, usize, String) {
    let b = std::fs::read(path).unwrap();
    let cs = riff_chunks(&b);
    let find = |id: &[u8; 4]| {
        cs.iter()
            .find(|(i, _, _)| i == id)
            .map(|&(_, body, size)| &b[body..body + size])
            .unwrap_or_else(|| panic!("no {} chunk", String::from_utf8_lossy(id)))
    };
    let fmt = find(b"fmt ");
    let channels = u16::from_le_bytes(fmt[2..4].try_into().unwrap()) as usize;
    let pcm = find(b"data")
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| (i32::from(c[0]) << 8 | i32::from(c[1]) << 16 | i32::from(c[2]) << 24) >> 8)
        .collect();
    let axml = String::from_utf8(find(b"axml").to_vec()).unwrap();
    (pcm, channels, axml)
}

/// Decodes `name` to DAMF and to ADM, checks that both runs are clean, that
/// the two carry the same audio, that the ADM says what it replaced, and
/// returns the ADM's stderr and axml.
fn both_outputs_agree(name: &str, tag: &str, expected_channels: usize) -> (String, String) {
    let dir = temp(tag);
    let base_damf = dir.join("d");
    let base_adm = dir.join("a");
    let report = dir.join("loss.json");
    let damf = oadec(&[
        "decode",
        fixture(name).to_str().unwrap(),
        "--format",
        "damf",
        "-o",
        base_damf.to_str().unwrap(),
    ]);
    assert_eq!(damf.status.code(), Some(0), "damf: {}", stderr(&damf));
    let adm_run = oadec(&[
        "decode",
        fixture(name).to_str().unwrap(),
        "--format",
        "adm",
        "--loss-report",
        report.to_str().unwrap(),
        "-o",
        base_adm.to_str().unwrap(),
    ]);
    let err = stderr(&adm_run);
    assert_eq!(adm_run.status.code(), Some(0), "adm: {err}");
    assert!(
        err.contains("adm: profile reductions:")
            && err.contains("interpolation lengths replaced by 250 samples"),
        "the profile's fixed ramp is declared: {err}"
    );
    assert!(
        !err.contains("written with loss"),
        "nothing was dropped at the user's request: {err}"
    );

    let (damf_pcm, damf_channels) = caf(&dir.join("d.atmos.audio"));
    let (adm_pcm, adm_channels, axml) = adm(&dir.join("a.wav"));
    assert_eq!(damf_channels, expected_channels);
    assert_eq!(adm_channels, expected_channels);
    assert_eq!(adm_pcm.len(), damf_pcm.len(), "same frame count");
    assert!(
        adm_pcm == damf_pcm,
        "the ADM data and the DAMF audio differ"
    );
    assert!(
        adm_pcm.iter().any(|&s| s != 0),
        "the outputs carry audio, not silence"
    );

    assert!(axml.contains("audioObjectID=\"AO_1001\""));
    assert!(axml.contains("audioObjectID=\"AO_100b\""));
    assert!(axml.contains("<speakerLabel>RC_LFE</speakerLabel>"));
    assert!(axml.contains("interpolationLength=\"0.005208\""));
    assert!(!axml.contains("interpolationLength=\"0.032"));

    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(report["target"], "adm");
    assert_eq!(report["declared_loss"], false);
    assert!(
        report["losses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "ramp-replaced" && l["count"].as_u64().unwrap() > 0),
        "{report}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
    (err, axml)
}

/// TrueHD Atmos: 12 spatial clusters minus the LFE give eleven objects; the
/// conformed bed adds ten tracks.
#[test]
fn the_truehd_fixture_decodes_to_agreeing_damf_and_adm_outputs() {
    let (err, axml) = both_outputs_agree("authored-scene.mlp", "thd", 21);
    assert!(
        axml.contains("audioObjectName=\"Atmos_Obj_11\""),
        "{axml:.400}"
    );
    assert!(!axml.contains("audioObjectName=\"Atmos_Obj_12\""));
    assert!(!err.contains("not representable"), "{err}");
}

/// E-AC-3 JOC: the encoder writes fifteen objects and a trim element. Its warp
/// mode is warping, which is what the encoder writes again when an output says
/// nothing, so nothing is lost and the run must not say otherwise.
#[test]
fn the_joc_fixture_decodes_to_agreeing_damf_and_adm_outputs() {
    let (err, axml) = both_outputs_agree("authored-scene.ec3", "joc", 25);
    assert!(
        axml.contains("audioObjectName=\"Atmos_Obj_15\""),
        "{axml:.400}"
    );
    assert!(!err.contains("warp mode"), "{err}");
}

/// The `dbmd` chunk of a WAVE file, by walking its chunks.
fn dbmd_chunk(path: &Path) -> Vec<u8> {
    let b = std::fs::read(path).unwrap();
    let mut pos = 12;
    while pos + 8 <= b.len() {
        let size = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == b"dbmd" {
            return b[pos + 8..pos + 8 + size].to_vec();
        }
        pos += 8 + size + (size & 1);
    }
    panic!("no dbmd chunk in {}", path.display());
}

/// `--warp-mode` reaches the two outputs where Dolby's converter puts it:
/// `warpMode` in the `.atmos` header and byte 152 of `dbmd` segment 9. `stream`
/// takes what the stream declares, and is what the outputs do without the
/// option (round 10, of every codec); `none` names none, as 0.12.0 did. The
/// first payload of the TrueHD fixture declares none (it has no trim
/// element), so its output without the option names none, as before, and
/// says nothing of it: only `stream` asked says the stream declares none.
#[test]
fn warp_mode_reaches_the_damf_header_and_the_adm_dbmd() {
    let dir = temp("warp");
    let joc = fixture("authored-scene.ec3");
    let thd = fixture("authored-scene.mlp");
    let header = |input: &Path, tag: &str, warp: Option<&str>| {
        let base = dir.join(tag);
        let base_text = base.to_str().unwrap().to_owned();
        let mut args = vec!["decode", input.to_str().unwrap(), "--format", "damf"];
        args.extend(["-o", base_text.as_str()]);
        if let Some(w) = warp {
            args.extend(["--warp-mode", w]);
        }
        let o = oadec(&args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        (
            std::fs::read_to_string(dir.join(format!("{tag}.atmos"))).unwrap(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };

    let (none, _) = header(&joc, "none", Some("none"));
    assert!(!none.contains("warpMode"), "{none}");
    let (kept, err) = header(&joc, "kept", Some("stream"));
    assert!(kept.contains("    warpMode: warping\n"), "{kept}");
    assert!(!err.contains("warp mode"), "{err}");
    let (plain, err) = header(&joc, "plain", None);
    assert_eq!(
        plain.replace("plain.", "kept."),
        kept,
        "an E-AC-3 output keeps the stream's warp mode by default"
    );
    assert!(!err.contains("warp mode"), "{err}");

    let (forced, err) = header(&joc, "forced", Some("lo-ro"));
    assert!(forced.contains("    warpMode: LoRo\n"), "{forced}");
    assert!(
        err.contains("approximations: 1 warp mode setting"),
        "the stream says warping and the output says otherwise: {err}"
    );

    let (thd_kept, err) = header(&thd, "thd", Some("stream"));
    assert!(!thd_kept.contains("warpMode"), "{thd_kept}");
    assert!(err.contains("declares no warp mode"), "{err}");
    let (thd_set, _) = header(&thd, "thdset", Some("normal"));
    assert!(thd_set.contains("    warpMode: normal\n"), "{thd_set}");
    let (thd_plain, err) = header(&thd, "thdplain", None);
    assert!(!thd_plain.contains("warpMode"), "{thd_plain}");
    assert!(!err.contains("warp mode"), "{err}");

    const WARP: usize = 4 + 100 + 3 + 152;
    for (arg, byte) in [
        (None, 0x81),
        (Some("none"), 0x84),
        (Some("stream"), 0x81),
        (Some("pro-logic-iix"), 0x82),
    ] {
        let base = dir.join("adm");
        let base_text = base.to_str().unwrap().to_owned();
        let mut args = vec!["decode", joc.to_str().unwrap(), "--format", "adm"];
        args.extend(["-o", base_text.as_str()]);
        if let Some(w) = arg {
            args.extend(["--warp-mode", w]);
        }
        let o = oadec(&args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(dbmd_chunk(&dir.join("adm.wav"))[WARP], byte, "{arg:?}");
    }

    let o = oadec(&[
        "decode",
        joc.to_str().unwrap(),
        "--format",
        "pcm",
        "-o",
        dir.join("x.pcm").to_str().unwrap(),
        "--warp-mode",
        "stream",
    ]);
    assert!(
        !o.status.success(),
        "a sample output has no warp mode to carry"
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(
            "--warp-mode applies to --format damf or adm, and to --render 2.0, 5.1, 5.1.2 or 5.1.4"
        ),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `-p 2` used to be accepted and ignored by the object formats.
#[test]
fn a_presentation_other_than_three_is_refused_with_the_object_formats() {
    let dir = temp("presentation");
    let out = oadec(&[
        "decode",
        fixture("authored-scene.mlp").to_str().unwrap(),
        "-p",
        "2",
        "--format",
        "adm",
        "-o",
        dir.join("x").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("--presentation 2 does not apply to --format adm"),
        "{}",
        stderr(&out)
    );
    assert!(!dir.join("x.wav").exists(), "nothing is written");
    let ok = oadec(&[
        "decode",
        fixture("authored-scene.mlp").to_str().unwrap(),
        "-p",
        "3",
        "--format",
        "adm",
        "-o",
        dir.join("y").to_str().unwrap(),
    ]);
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The real-ramp mode is outside the Dolby profile: it says so, marks the
/// file, writes the source ramps, and cannot carry the Dolby origin tag.
#[test]
fn real_interpolation_is_marked_and_refuses_the_dolby_origin_tag() {
    let dir = temp("real");
    let refused = oadec(&[
        "decode",
        fixture("authored-scene.mlp").to_str().unwrap(),
        "--format",
        "adm",
        "--adm-interpolation",
        "real",
        "--dolby-origin-tag",
        "-o",
        dir.join("x").to_str().unwrap(),
    ]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert!(stderr(&refused).contains("cannot carry the Dolby origin tag"));

    let real = oadec(&[
        "decode",
        fixture("authored-scene.mlp").to_str().unwrap(),
        "--format",
        "adm",
        "--adm-interpolation",
        "real",
        "-o",
        dir.join("r").to_str().unwrap(),
    ]);
    let err = stderr(&real);
    assert_eq!(real.status.code(), Some(0), "{err}");
    assert!(
        err.contains("written outside the Dolby Atmos master ADM profile"),
        "{err}"
    );
    assert!(!err.contains("interpolation lengths replaced"), "{err}");
    let bytes = std::fs::read(dir.join("r.wav")).unwrap();
    let (_, _, axml) = adm(&dir.join("r.wav"));
    assert!(
        axml.contains("interpolationLength=\"0.0320000000\""),
        "the 1536-sample ramps"
    );
    assert!(!axml.contains("interpolationLength=\"0.005208\""));
    assert!(
        String::from_utf8_lossy(&bytes).contains("non-profile: real interpolation lengths"),
        "the dbmd tool string marks the file"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A scene, a stereo stream without objects and another scene: an object
/// output that splits writes two parts, and they differ.
fn two_parts() -> Vec<u8> {
    [
        "authored-scene.mlp",
        "truehd-20-44k.thd",
        "trims/authored-scene-trims.thd",
    ]
    .iter()
    .flat_map(|name| std::fs::read(fixture(name)).unwrap())
    .collect()
}

/// The events of an ADM file wait in a file beside it once there are many:
/// the bytes are those of events kept in memory, part by part of a split
/// output too, and the file is gone after. The build of the tests sends every
/// event there for an output whose name holds `spool-at-once`.
#[test]
fn r21_p2_events_on_the_disk_write_the_same_adm_file() {
    let dir = temp("spool");
    let split = dir.join("split.thd");
    std::fs::write(&split, two_parts()).unwrap();
    for (input, parts, more) in [
        (fixture("authored-scene.mlp"), 1, &[][..]),
        (fixture("authored-scene.ec3"), 1, &["--all-events"][..]),
        (split, 2, &["--on-layout-change", "split"][..]),
    ] {
        let mut wrote = Vec::new();
        for name in ["memory", "spool-at-once"] {
            let out = dir.join("out").join(name);
            std::fs::create_dir_all(out.parent().unwrap()).unwrap();
            let mut args = vec!["decode", input.to_str().unwrap(), "--format", "adm"];
            args.extend_from_slice(more);
            args.extend_from_slice(&["-o", out.to_str().unwrap()]);
            let ran = oadec(&args);
            // a directory is listed in no order
            let mut names: Vec<PathBuf> = std::fs::read_dir(out.parent().unwrap())
                .unwrap()
                .map(|f| f.unwrap().path())
                .collect();
            names.sort();
            let files: Vec<Vec<u8>> = names.iter().map(|f| std::fs::read(f).unwrap()).collect();
            assert_eq!(files.len(), parts, "{name}: {}", stderr(&ran));
            assert!(files.windows(2).all(|two| two[0] != two[1]), "equal parts");
            wrote.push((ran.status.code(), files));
            std::fs::remove_dir_all(out.parent().unwrap()).unwrap();
        }
        assert!(wrote[0] == wrote[1], "{} differs", input.display());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file for the events that cannot be made, written or read is a failed
/// write: exit 2, what failed is named, and nothing is left but the files
/// that were there. So it is where a write fails with the decode under way,
/// the buffer in front of the file being full, and where the second part of a
/// split output fails after the first was closed.
#[test]
fn r21_p2_events_that_are_not_kept_exit_2_and_leave_nothing() {
    let dir = temp("spool-refused");
    let (long, split) = (dir.join("long.ec3"), dir.join("split.thd"));
    let scene = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    std::fs::write(&long, scene.repeat(6)).unwrap();
    std::fs::write(&split, two_parts()).unwrap();
    for (input, more, part) in [
        (fixture("authored-scene.mlp"), &[][..], ""),
        (fixture("authored-scene.ec3"), &[], ""),
        (long, &["--all-events"], ""),
        (split, &["--on-layout-change", "split"], ".002"),
    ] {
        let at = input.display();
        for (name, doing) in [
            ("spool-not-made", "making a spool file in "),
            ("spool-not-written", "writing the spool file "),
            ("spool-not-read", "reading the spool file "),
        ] {
            let only = if part.is_empty() { "" } else { ".002-only" };
            let name = format!("{name}{only}");
            let to = dir.join("out");
            std::fs::create_dir(&to).unwrap();
            let file = to.join(format!("{name}{part}.wav"));
            let mut there = vec![to.join(format!("{name}.wav")), file.clone()];
            there.sort();
            there.dedup();
            for old in &there {
                std::fs::write(old, b"old").unwrap();
            }
            let out = to.join(&name);
            let mut args = vec!["decode", input.to_str().unwrap(), "--format", "adm"];
            args.extend_from_slice(more);
            args.extend_from_slice(&["-o", out.to_str().unwrap()]);
            let ran = oadec(&args);
            let said = stderr(&ran);
            assert_eq!(ran.status.code(), Some(2), "{at} {name}: {said}");
            assert!(
                said.contains(&format!("writing {}: {doing}", file.display())),
                "{at}: {said}"
            );
            let mut left: Vec<PathBuf> = std::fs::read_dir(&to)
                .unwrap()
                .map(|f| f.unwrap().path())
                .collect();
            left.sort();
            assert_eq!(left, there, "{at} {name}");
            for old in &there {
                assert_eq!(std::fs::read(old).unwrap(), b"old", "{at} {name}");
            }
            std::fs::remove_dir_all(&to).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
