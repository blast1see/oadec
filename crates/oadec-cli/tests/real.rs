//! Real-media checks, opt-in through `OADEC_MEDIA` (the work directory holding
//! `thd/`, `ec3/`, `clips/` and the reference outputs). Every test is
//! `#[ignore]`d so a plain `cargo test` never touches the media:
//!
//! ```text
//! OADEC_MEDIA=work cargo test --release -p oadec-cli --test real -- --ignored
//! ```
//!
//! Asking for `--ignored` is asking for the conformance suite, so a run that
//! cannot reach the media **fails**. These tests used to print "skipping" and
//! return `Ok`, which meant the documented command reported ten passes in
//! 0.00 s with nothing decoded -- a green result that proved nothing. A
//! conformance suite that cannot run has to say so in the only way a test
//! harness can.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn media_dir() -> PathBuf {
    let Some(dir) = std::env::var_os("OADEC_MEDIA").map(PathBuf::from) else {
        panic!(
            "OADEC_MEDIA is not set, so the conformance suite cannot run. \
             Point it at the work directory holding thd/, ec3/ and clips/, or \
             run `cargo test` without `--ignored` for the unit tests alone."
        );
    };
    assert!(
        dir.is_dir(),
        "OADEC_MEDIA is {}, which is not a directory",
        dir.display()
    );
    dir
}

/// A file the test needs. Missing material fails the test: a conformance check
/// that quietly skipped its input would report a pass it did not earn.
fn require(path: &Path) -> &Path {
    assert!(
        path.exists(),
        "{} is missing; the conformance suite needs it",
        path.display()
    );
    path
}

fn verify_json(path: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("verify")
        .arg("--json")
        .arg(path)
        .output()
        .expect("run oadec verify");
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "verify output of {} is not JSON ({e}): {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn nonzero_failures(report: &Value) -> Vec<String> {
    let failures = report["failures"].as_object().expect("failures object");
    // A check of the AC-3 family is a rule and a counter, one fact told
    // twice: wherever the counters of a real stream are read here, the rules
    // that fired are held to them, and every counter that is not zero to
    // having its rule.
    if report["syntax"].is_string() {
        let rules = report["diagnostics"]["rules"]
            .as_array()
            .expect("the rules that fired");
        for rule in rules {
            // a rule that came with its name is counted nowhere but in itself
            let Some(counter) = rule["legacy_counter"].as_str() else {
                continue;
            };
            assert_eq!(
                failures[counter], rule["magnitude"],
                "{}: {}",
                rule["id"], report["failures"]
            );
        }
        for (counter, count) in failures {
            assert!(
                count.as_u64() == Some(0)
                    || rules
                        .iter()
                        .any(|rule| rule["legacy_counter"] == counter.as_str()),
                "{counter} counts {count} and no rule fired"
            );
        }
    }
    failures
        .iter()
        .filter(|(_, v)| v.as_u64() != Some(0))
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// `title-137.thd` parses cleanly in full and agrees with the other public decoder on
/// the access-unit count and the substream layout.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn title_137_is_clean_and_matches_the_reference_layout() {
    let media = media_dir();
    let report = verify_json(&media.join("thd").join("title-137.thd"));
    assert_eq!(
        nonzero_failures(&report),
        Vec::<String>::new(),
        "first error: {:?}",
        report["first_error"]
    );
    assert_eq!(report["clean"], Value::Bool(true));
    assert_eq!(report["units"].as_u64(), Some(6_058_052));
    assert_eq!(report["major_syncs"].as_u64(), Some(47_719));
    // The speed of this pass used to be asserted here. A conformance test that
    // fails when something else is using the disk says nothing about
    // conformance; `tools/bench.py --verify-floor` holds the speed, measured
    // on a stream read into the cache first.

    let reference = media.join("ref-truehdd").join("title-137.verify.json");
    let text = std::fs::read_to_string(require(&reference)).expect("read the truehdd reference");
    let other: Value = serde_json::from_str(&text).expect("reference JSON");
    assert_eq!(other["access_units"], report["units"]);
    let ours = report["substreams"].as_array().expect("substreams");
    for prop in other["substream_properties"]
        .as_array()
        .expect("properties")
    {
        let i = prop["index"].as_u64().expect("index") as usize;
        let first = &ours[i]["first_restart"];
        assert_eq!(
            first["min_chan"], prop["min_chan"],
            "substream {i} min_chan"
        );
        assert_eq!(
            first["max_chan"], prop["max_chan"],
            "substream {i} max_chan"
        );
        assert_eq!(
            first["max_matrix_chan"], prop["max_matrix_chan"],
            "substream {i} max_matrix_chan"
        );
        let word = format!("0x{}", prop["restart_sync_word"].as_str().unwrap_or(""));
        assert_eq!(
            first["sync_word"].as_str(),
            Some(word.as_str()),
            "substream {i} sync word"
        );
    }
}

/// Every TrueHD stream in the corpus parses cleanly, every substream of every
/// access unit.
#[test]
#[ignore = "needs OADEC_MEDIA; several minutes"]
fn every_truehd_stream_is_clean() {
    let media = media_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(media.join("thd"))
        .expect("thd directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "thd"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no .thd files under OADEC_MEDIA/thd");
    let mut problems = Vec::new();
    for file in &files {
        let report = verify_json(file);
        let failures = nonzero_failures(&report);
        eprintln!(
            "{}: {} units, {:.0}x realtime, failures {:?}",
            file.display(),
            report["units"],
            report["realtime_factor"].as_f64().unwrap_or(0.0),
            failures
        );
        if !failures.is_empty() || report["clean"] != Value::Bool(true) {
            problems.push(format!(
                "{}: {failures:?} first error {:?}",
                file.display(),
                report["first_error"]
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The union of the coding tools a set of reports used.
fn coverage_union(reports: &[Value]) -> Vec<String> {
    let mut tools: Vec<String> = reports
        .iter()
        .filter_map(|r| r["coverage"].as_array())
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    tools.sort();
    tools.dedup();
    tools
}

/// Two short E-AC-3 clips encoded at low data rates exercise the paths the
/// film corpus never reaches: the adaptive hybrid transform and spectral
/// extension. Both decode without a single failure.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_low_rate_clips_exercise_aht_and_spectral_extension() {
    let media = media_dir();
    let clips = [
        (
            "title-137-head-spx192.ec3",
            &["aht", "spectral-extension"][..],
        ),
        ("title-137-head-aht384.ec3", &["aht"][..]),
    ];
    for (name, expected) in clips {
        let path = media.join("ec3").join(name);
        require(&path);
        let report = verify_json(&path);
        assert_eq!(
            nonzero_failures(&report),
            Vec::<String>::new(),
            "{name} first error: {:?}",
            report["first_error"]
        );
        assert_eq!(report["clean"], Value::Bool(true), "{name}");
        let tools = coverage_union(std::slice::from_ref(&report));
        for tool in expected {
            assert!(
                tools.iter().any(|t| t == tool),
                "{name} does not use {tool}: {tools:?}"
            );
        }
        assert!(
            report["aht_frames"].as_u64().unwrap_or(0) > 0,
            "{name}: no frame used the adaptive hybrid transform"
        );
    }
}

/// Every AC-3 family stream in the corpus decodes cleanly: no sync loss, no
/// skipped byte, no CRC failure, and every metadata payload parses. Together
/// the corpus must still cover the tools that are easy to get wrong.
#[test]
#[ignore = "needs OADEC_MEDIA; several minutes"]
fn every_eac3_stream_is_clean() {
    let media = media_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(media.join("ec3"))
        .expect("ec3 directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| matches!(x, "ec3" | "eac3" | "ac3"))
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no streams under OADEC_MEDIA/ec3");
    let mut problems = Vec::new();
    let mut reports = Vec::new();
    for file in &files {
        let report = verify_json(file);
        let failures = nonzero_failures(&report);
        eprintln!(
            "{}: {} frames, {:?}, failures {failures:?}",
            file.display(),
            report["frames"],
            report["coverage"]
        );
        if !failures.is_empty() || report["clean"] != Value::Bool(true) {
            problems.push(format!(
                "{}: {failures:?} first error {:?}",
                file.display(),
                report["first_error"]
            ));
        }
        reports.push(report);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let tools = coverage_union(&reports);
    for tool in [
        "coupling",
        "rematrixing",
        "block-switching",
        "dither",
        "skip-fields",
        "aht",
        "spectral-extension",
    ] {
        assert!(
            tools.iter().any(|t| t == tool),
            "the corpus no longer covers {tool}: {tools:?}"
        );
    }
}

/// Enhanced coupling as an encoder writes it. The four clips are stereo at
/// 64 kbit/s, where the encoder couples from the lowest sub-band: the coupling
/// channel begins at band 13 and the two channels end there, which nothing
/// made here ever did, and the excitation function has to do two things the
/// clause does not print (`oadec_eac3::bitalloc`). Read as printed, 12 to 52
/// per cent of the frames of a clip end in a mantissa code that does not
/// exist; the Dolby decoder reads every one.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn enhanced_coupling_from_an_encoder_decodes_clean() {
    let media = media_dir();
    for (name, frames) in [
        ("ecpl-low-steps.ec3", 626u64),
        ("ecpl-low-wide-noise.ec3", 751),
        ("ecpl-low-tones.ec3", 751),
        ("ecpl-low-bursts.ec3", 751),
    ] {
        let path = media.join("clips").join(name);
        require(&path);
        let report = verify_json(&path);
        assert_eq!(
            nonzero_failures(&report),
            Vec::<String>::new(),
            "{name} first error: {:?}",
            report["first_error"]
        );
        assert_eq!(report["clean"], Value::Bool(true), "{name}");
        // every frame of the file is decoded, not only the ones that parse
        assert_eq!(
            report["independent_frames"].as_u64(),
            Some(frames),
            "{name}"
        );
        assert_eq!(report["frames"].as_u64(), Some(frames), "{name}");
        let tools = coverage_union(std::slice::from_ref(&report));
        for tool in ["enhanced-coupling", "spectral-extension", "aht"] {
            assert!(
                tools.iter().any(|t| t == tool),
                "{name} does not use {tool}: {tools:?}"
            );
        }
        // nearly every frame is coupled; the few that are not have a block
        // that switches coupling off around a transient
        let coupled = report["ecpl_frames"].as_u64().unwrap_or(0);
        assert!(
            coupled + 8 >= frames,
            "{name}: {coupled} of {frames} frames"
        );
    }
}

/// Enhanced coupling decodes end to end. No stream of a library uses it, so
/// the material is made by `oadec eac3-ecpl-inject` from a stream that does use
/// standard coupling; `tools/` and `docs/evidence` record the comparison with
/// the two Dolby decoders. The check here is that the rewrite still produces a
/// stream both the parser and the decoder accept, in either reading of the
/// standard.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn enhanced_coupling_decodes_a_converted_stream() {
    let media = media_dir();
    let source = media.join("ec3/title-137-head-aht384.ec3");
    require(&source);
    let out = std::env::temp_dir().join("oadec-ecpl-test.ec3");
    let status = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("eac3-ecpl-inject")
        .arg(&source)
        .arg("-o")
        .arg(&out)
        .arg("--chaos")
        .arg("7")
        .status()
        .expect("run oadec eac3-ecpl-inject");
    assert!(status.success(), "the injector failed");

    let before = verify_json(&source);
    let report = verify_json(&out);
    assert!(
        nonzero_failures(&report).is_empty(),
        "the converted stream is not clean: {:?}, first error {:?}",
        nonzero_failures(&report),
        report["first_error"]
    );
    assert_eq!(report["frames"], before["frames"], "frame count changed");
    assert_eq!(report["samples"], before["samples"], "sample count changed");
    assert_eq!(
        report["ecpl_frames"], before["frames"],
        "not every frame ended up with enhanced coupling"
    );
    let tools = coverage_union(&[report]);
    assert!(
        tools.iter().any(|t| t == "enhanced-coupling"),
        "the converted stream does not report enhanced coupling: {tools:?}"
    );

    // the same stream through the ATSC reading of clause E.3.5.5
    let spec = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "pcm", "--ecpl-spec", "-o"])
        .arg(std::env::temp_dir().join("oadec-ecpl-test.f32"))
        .arg(&out)
        .output()
        .expect("run oadec decode --ecpl-spec");
    assert!(
        spec.status.success(),
        "the full enhanced coupling process failed: {}",
        String::from_utf8_lossy(&spec.stderr)
    );
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(std::env::temp_dir().join("oadec-ecpl-test.f32"));
}

/// The low-rate stream signals transient pre-noise processing, and applying it
/// must change only the frames that signal it and leave the sample count alone.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn transient_pre_noise_changes_only_what_it_should() {
    let media = media_dir();
    let file = media.join("ec3/title-137-head-spx192.ec3");
    require(&file);
    let report = verify_json(&file);
    assert!(
        nonzero_failures(&report).is_empty(),
        "{:?}",
        nonzero_failures(&report)
    );
    let tpnp = report["tpnp_frames"].as_u64().expect("tpnp_frames");
    assert!(tpnp > 0, "the low-rate stream no longer signals the tool");
    let transients = report["transients"].as_array().expect("transients");
    assert!(
        !transients.is_empty(),
        "the tool is signalled but no parameters came back"
    );
    for t in transients {
        let loc = t["loc"].as_u64().expect("loc");
        let len = t["len"].as_u64().expect("len");
        assert!(loc <= 1023 * 4, "transient location {loc} out of range");
        assert!(len <= 255, "time scaling length {len} out of range");
    }

    let dir = std::env::temp_dir();
    let mut sizes = Vec::new();
    for (name, extra) in [("tpnp-on", None), ("tpnp-off", Some("--no-tpnp"))] {
        let path = dir.join(format!("oadec-{name}.f32"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", "--format", "pcm", "-o"]).arg(&path);
        if let Some(flag) = extra {
            cmd.arg(flag);
        }
        let out = cmd.arg(&file).output().expect("run oadec decode");
        assert!(out.status.success(), "{name} decode failed");
        sizes.push(std::fs::metadata(&path).expect("output").len());
    }
    assert_eq!(
        sizes[0], sizes[1],
        "the correction changed the number of samples"
    );
    for name in ["tpnp-on", "tpnp-off"] {
        let _ = std::fs::remove_file(dir.join(format!("oadec-{name}.f32")));
    }
}

/// The pre-noise corrections are where the Dolby decoder has them. Two clips
/// of an encoder that writes the tool at a low rate carry transients: pink
/// noise in level steps (4 corrections) and bursts (18). Over the corrected
/// samples the decode is within 20 dB of the Dolby decode of the same stream,
/// where the decode without the tool is not within 5. A correction one block
/// early, as it was until the place was measured, is within 7 dB on neither.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_pre_noise_corrections_are_where_the_dolby_decoder_has_them() {
    // The reference decoder hands its samples out 32 later than oadec does,
    // and lower by the dialogue normalisation it applies: 31 - 24 dB.
    const LATE: usize = 32;
    const CHANNELS: usize = 2;
    let gain = 10f64.powf(-7.0 / 20.0);
    let media = media_dir();
    let dir = std::env::temp_dir().join(format!("oadec-pre-noise-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch directory");
    for name in ["ecpl-low-steps", "ecpl-low-bursts"] {
        let file = media.join(format!("clips/{name}.ec3"));
        let dolby = media.join(format!("ref-drp/ecpl/{name}.f32"));
        require(&file);
        assert!(
            dolby.exists(),
            "{} is missing, so the place cannot be judged",
            dolby.display()
        );
        let report = verify_json(&file);
        let transients = report["transients"].as_array().expect("transients");
        assert!(!transients.is_empty(), "{name} codes no transient");
        let decode = |tag: &str, extra: &[&str]| {
            let path = dir.join(format!("{name}-{tag}.f32"));
            let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
                .args(["decode", "--format", "pcm", "-o"])
                .arg(&path)
                .args(extra)
                .arg(&file)
                .output()
                .expect("run oadec decode");
            assert!(out.status.success(), "{name} {tag}: the decode failed");
            floats(&path)
        };
        let with = decode("with", &[]);
        let without = decode("without", &["--no-tpnp"]);
        let reference = floats(&dolby);
        assert_eq!(with.len(), without.len(), "{name}");

        let (mut signal, mut near, mut far) = (0.0f64, 0.0f64, 0.0f64);
        for t in transients {
            let frame = t["frame"].as_u64().expect("frame") as usize;
            let ch = t["channel"].as_u64().expect("channel") as usize;
            let loc = t["loc"].as_u64().expect("loc") as usize;
            let len = t["len"].as_u64().expect("len") as usize;
            // one block into the frame as it is handed out (clause E.2.7.1,
            // as the Dolby decoders count it)
            let at = frame * 1536 + 256 + loc;
            let pre_noise = at - (at / 256 - 1) * 256;
            let total = pre_noise + len + 256;
            for i in at - total..at {
                let want = reference[(i + LATE) * CHANNELS + ch] / gain;
                signal += want * want;
                near += (want - with[i * CHANNELS + ch]).powi(2);
                far += (want - without[i * CHANNELS + ch]).powi(2);
            }
        }
        let below = |noise: f64| 10.0 * (signal / noise).log10();
        assert!(
            below(near) > 20.0,
            "{name}: the corrections are {:.1} dB below the Dolby decode",
            below(near)
        );
        assert!(
            below(far) < 5.0,
            "{name}: without the tool the same samples are {:.1} dB below it",
            below(far)
        );
    }
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// Downmix configuration 4 decodes to objects.
///
/// It needs a seven-channel JOC downmix, a seven-channel downmix needs a
/// dependent substream, and until those were decoded the configuration was
/// unreachable -- which is why nothing measured before this release had ever
/// carried it. Table 47 of TS 103 420 ends configurations 2 and 4 in the top
/// front pair and not the rear one, and reading it as configuration 1 leaves a
/// real stream's height channels unmapped and the decode refused.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn downmix_configuration_four_decodes_to_objects() {
    let media = media_dir();
    let file = media.join("clips/title-082-cfg4-head.ec3");
    require(&file);

    let info = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["info", "--json"])
        .arg(&file)
        .output()
        .expect("run oadec info");
    let v: Value = serde_json::from_slice(&info.stdout).expect("info json");
    let configs: Vec<u64> = v["joc"]["downmix_configs"]
        .as_array()
        .expect("downmix configs")
        .iter()
        .filter_map(serde_json::Value::as_u64)
        .collect();
    assert!(
        configs.contains(&4),
        "the clip no longer carries configuration 4: {configs:?}"
    );
    let names: Vec<&str> = v["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .map(|n| n.as_str().unwrap_or(""))
        .collect();
    assert!(
        names.contains(&"Vhl") && names.contains(&"Vhr"),
        "the height pair the seven-channel downmix needs is missing: {names:?}"
    );

    let base = std::env::temp_dir().join("oadec-cfg4");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "damf", "--no-bed-conform", "-o"])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        matches!(out.status.code(), Some(0) | Some(7)),
        "configuration 4 did not decode: {text}"
    );
    assert!(
        text.contains("over 7 downmix channels (config 4)"),
        "the pipeline did not report seven inputs at configuration 4: {text}"
    );
    let audio = base.with_extension("atmos.audio");
    let len = std::fs::metadata(&audio).expect("decoded audio").len();
    assert!(len > 0, "no object audio was written");
    for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!("oadec-cfg4{ext}")));
    }
}

/// The core decoder's own options reach the object path.
///
/// `decode --format damf` on an E-AC-3 stream used to build the core decoder
/// with its defaults and ignore `--no-dither`, `--no-tpnp` and `--ecpl-spec`
/// entirely, so three measurement flags read as applied and were not. The way
/// to know is to ask for one and see the output move: dither is substituted for
/// zero-bit mantissas, so turning it off has to change the objects.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_core_options_reach_the_object_path() {
    let media = media_dir();
    let file = media.join("clips/title-017-web-head.ec3");
    require(&file);
    let dir = std::env::temp_dir();
    let mut payloads = Vec::new();
    for (name, extra) in [("dither-on", None), ("dither-off", Some("--no-dither"))] {
        let base = dir.join(format!("oadec-{name}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", "--format", "damf", "--no-bed-conform", "-o"])
            .arg(&base);
        if let Some(flag) = extra {
            cmd.arg(flag);
        }
        let out = cmd.arg(&file).output().expect("run oadec decode");
        // a cut clip ends mid-frame, so exit 7 is the integrity policy at work
        assert!(
            matches!(out.status.code(), Some(0) | Some(7)),
            "{name} decode exited {:?}",
            out.status.code()
        );
        let audio = dir.join(format!("oadec-{name}.atmos.audio"));
        payloads.push(std::fs::read(&audio).expect("decoded audio"));
    }
    assert_eq!(
        payloads[0].len(),
        payloads[1].len(),
        "turning dither off changed the number of samples"
    );
    assert_ne!(
        payloads[0], payloads[1],
        "--no-dither did not reach the object path"
    );
    for name in ["dither-on", "dither-off"] {
        for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
            let _ = std::fs::remove_file(dir.join(format!("oadec-{name}{ext}")));
        }
    }
}

/// An object output and `--core-only` are contradictory and are refused.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn core_only_is_refused_with_an_object_output() {
    let media = media_dir();
    let file = media.join("clips/title-017-web-head.ec3");
    require(&file);
    let base = std::env::temp_dir().join("oadec-core-only-objects");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "damf", "--core-only", "-o"])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(!out.status.success(), "the combination was accepted");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        text.contains("--core-only"),
        "the refusal does not name the flag: {text}"
    );
}

/// Enhanced coupling and JOC in one stream. Nothing in the wild carries both,
/// so the material is made here: a JOC encode low enough to use coupling, then
/// converted. This is the case where the enhanced coupling lookahead meets the
/// object pipeline, so a frame held back or counted twice would show up as a
/// changed object length or a lost metadata event.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn enhanced_coupling_survives_the_object_pipeline() {
    let media = media_dir();
    let source = media.join("ec3/title-137-head-joc384.ec3");
    require(&source);
    let dir = std::env::temp_dir();
    let converted = dir.join("oadec-joc-ecpl.ec3");
    let status = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("eac3-ecpl-inject")
        .arg(&source)
        .arg("-o")
        .arg(&converted)
        .args(["--chaos", "5"])
        .status()
        .expect("run oadec eac3-ecpl-inject");
    assert!(status.success(), "the injector failed");

    // objects out of the plain stream, then out of the converted one in both
    // readings of the standard
    let mut runs = Vec::new();
    for (name, input, extra) in [
        ("plain", source.as_path(), None),
        ("ecpl-dolby", converted.as_path(), None),
        ("ecpl-spec", converted.as_path(), Some("--ecpl-spec")),
        // the low-band quadrature filter must not change the length either
        (
            "flat-quadrature",
            source.as_path(),
            Some("--flat-quadrature"),
        ),
    ] {
        let out = dir.join(format!("oadec-objects-{name}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", "--format", "damf", "-o"]).arg(&out);
        if let Some(flag) = extra {
            cmd.arg(flag);
        }
        let res = cmd.arg(input).output().expect("run oadec decode");
        assert!(
            res.status.success(),
            "{name} object decode failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let log = String::from_utf8_lossy(&res.stderr).into_owned();
        let audio = out.with_extension("atmos.audio");
        let size = std::fs::metadata(&audio)
            .unwrap_or_else(|e| panic!("{name}: {} ({e})", audio.display()))
            .len();
        runs.push((name, size, log));
        for ext in ["atmos", "atmos.audio", "atmos.metadata"] {
            let _ = std::fs::remove_file(out.with_extension(ext));
        }
    }
    let _ = std::fs::remove_file(&converted);

    let events = |log: &str| {
        log.split_whitespace()
            .zip(log.split_whitespace().skip(1))
            .find(|(_, w)| *w == "events,")
            .map(|(n, _)| n.to_string())
    };
    let (_, base_size, base_log) = &runs[0];
    for (name, size, log) in &runs[1..] {
        assert_eq!(
            size, base_size,
            "{name} changed the object length: {size} against {base_size}"
        );
        assert_eq!(
            events(log),
            events(base_log),
            "{name} changed the metadata event count"
        );
        assert!(
            !log.contains("out-of-order events)") || log.contains("0 out-of-order events)"),
            "{name} reported out-of-order metadata events"
        );
    }
}

/// Relabelling the downmix configuration must move three bits and nothing
/// else: the payloads still parse to the byte and every frame check still
/// passes.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn relabelling_the_downmix_configuration_moves_only_three_bits() {
    let media = media_dir();
    let source = media.join("clips/title-171-joc-head.ec3");
    require(&source);
    let out = std::env::temp_dir().join("oadec-joc-cfg0.ec3");
    let status = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("eac3-joc-config")
        .arg(&source)
        .args(["-o"])
        .arg(&out)
        .args(["--dmx-config", "0"])
        .status()
        .expect("run oadec eac3-joc-config");
    assert!(status.success(), "the relabel failed");

    let before = verify_json(&source);
    let after = verify_json(&out);
    assert_eq!(after["joc"]["downmix_configs"], serde_json::json!([0]));
    assert_eq!(before["joc"]["downmix_configs"], serde_json::json!([3]));
    for key in ["parsed", "errors", "size_mismatches", "non_zero_padding"] {
        assert_eq!(after["joc"][key], before["joc"][key], "joc.{key}");
    }
    assert_eq!(
        after["joc"]["objects_per_payload"],
        before["joc"]["objects_per_payload"]
    );
    assert!(
        nonzero_failures(&after).is_empty(),
        "{:?}",
        nonzero_failures(&after)
    );
    assert_eq!(after["emdf"]["oamd_ok"], before["emdf"]["oamd_ok"]);

    // three bits per frame, plus the two bytes of frame check they force
    let a = std::fs::read(&source).expect("read the source");
    let b = std::fs::read(&out).expect("read the relabelled stream");
    let n = a.len().min(b.len());
    let differing = (0..n).filter(|&i| a[i] != b[i]).count();
    let frames = before["frames"].as_u64().expect("frames") as usize;
    assert!(
        differing <= frames * 4,
        "{differing} bytes differ over {frames} frames"
    );
    let _ = std::fs::remove_file(&out);
}

/// The metadata scanner and the verifier walk the same streams by different
/// routes, so they must agree about how many EMDF containers are there. They
/// did not: the scanner used to hunt the sync word in the raw frame bytes,
/// which finds only the containers that land on a byte boundary.
///
/// The configuration 4 head carries its containers in the dependent substream
/// and other data in the skip fields of its AC-3 core. Those core frames have
/// lost nothing, and a scanner that judged the whole stream at once counted
/// 1 748 of them as missing containers.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_metadata_scanner_and_the_verifier_count_the_same_containers() {
    let media = media_dir();
    for name in [
        "clips/title-171-joc-head.ec3",
        "clips/title-108-joc-head.ec3",
        "clips/title-017-web-head.ec3",
        "clips/title-082-cfg4-head.ec3",
        "ec3/title-137-head-joc384.ec3",
    ] {
        let file = media.join(name);
        require(&file);
        let verify = verify_json(&file);
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["emdf", "--json"])
            .arg(&file)
            .output()
            .expect("run oadec emdf");
        let scan: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{name}: emdf output is not JSON ({e})"));
        let want = verify["emdf"]["containers"].as_u64();
        assert_eq!(scan["containers"].as_u64(), want, "{name}: container count");
        assert_eq!(
            scan["container_errors"].as_u64(),
            Some(0),
            "{name}: {}",
            scan["first_error"]
        );
        assert_eq!(
            scan["oamd_payloads"].as_u64(),
            verify["emdf"]["oamd_ok"].as_u64(),
            "{name}: OAMD payload count"
        );
    }
}

/// Every JOC stream carries an EMDF container with both metadata payloads in
/// every frame, and all of them parse to the byte.
#[test]
#[ignore = "needs OADEC_MEDIA; several minutes"]
fn joc_streams_carry_object_metadata_in_every_frame() {
    let media = media_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(media.join("ec3"))
        .expect("ec3 directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "ec3"))
        .collect();
    files.sort();
    let mut joc_streams = 0;
    for file in &files {
        let report = verify_json(file);
        if report["joc"].is_null() {
            continue;
        }
        joc_streams += 1;
        let frames = report["frames"].as_u64().expect("frames");
        let emdf = &report["emdf"];
        let joc = &report["joc"];
        eprintln!(
            "{}: {frames} frames, {} JOC payloads, downmix configs {:?}",
            file.display(),
            emdf["joc_payloads"],
            joc["downmix_configs"]
        );
        assert_eq!(emdf["container_errors"].as_u64(), Some(0), "{file:?}");
        assert_eq!(emdf["oamd_errors"].as_u64(), Some(0), "{file:?}");
        assert_eq!(joc["errors"].as_u64(), Some(0), "{file:?}");
        assert_eq!(joc["size_mismatches"].as_u64(), Some(0), "{file:?}");
        assert_eq!(
            emdf["oamd_ok"].as_u64(),
            Some(frames),
            "{file:?}: an object metadata payload is missing from some frame"
        );
        assert_eq!(
            emdf["joc_payloads"].as_u64(),
            Some(frames),
            "{file:?}: a JOC payload is missing from some frame"
        );
    }
    assert!(joc_streams > 0, "no JOC stream under OADEC_MEDIA/ec3");
}

/// A Dolby Digital Plus 7.1 programme decodes to its whole channel set.
///
/// The stream is an AC-3 5.1 core followed by an E-AC-3 dependent substream
/// whose custom channel map names Ls, Rs and the rear pair, so the programme is
/// eight channels: the dependent substream's discrete surrounds replace the
/// core's matrixed ones and its rear pair is added (clause E.2.8.2). Before
/// dependent substreams were decoded this file gave six channels and `verify`
/// still called it clean.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_seven_one_programme_decodes_to_eight_channels() {
    let media = media_dir();
    let file = media.join("ec3").join("ddp71-title-002-head.ec3");
    require(&file);

    let report = verify_json(&file);
    let channels: Vec<&str> = report["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .map(|v| v.as_str().expect("channel name"))
        .collect();
    assert_eq!(
        channels,
        ["L", "C", "R", "Ls", "Rs", "LFE", "Lrs", "Rrs"],
        "the programme is the core's channels with the dependent substream's merged in"
    );
    assert_eq!(
        nonzero_failures(&report),
        Vec::<String>::new(),
        "first error: {:?}",
        report["first_error"]
    );
    assert_eq!(report["clean"], Value::Bool(true));
    assert!(
        report["dependent_frames"].as_u64().unwrap_or(0) > 0,
        "the file carries a dependent substream"
    );
    let parts = report["program"].as_array().expect("program");
    assert_eq!(
        parts.len(),
        2,
        "one independent and one dependent substream"
    );
    assert_eq!(parts[1]["substream"], Value::from("dependent 0"));
    assert_eq!(parts[1]["merged"], Value::Bool(true));

    let samples = report["samples"].as_u64().expect("samples");
    let dir = std::env::temp_dir();
    for (name, args, want) in [
        ("programme", &[][..], 8u64),
        ("core", &["--core-only"][..], 6),
    ] {
        let out = dir.join(format!("oadec-ddp71-{name}.f32"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", "--format", "pcm", "-o"]).arg(&out);
        cmd.args(args);
        let res = cmd.arg(&file).output().expect("run oadec decode");
        assert!(
            res.status.success(),
            "{name} decode failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let size = std::fs::metadata(&out).expect("output").len();
        assert_eq!(
            size,
            samples * want * 4,
            "{name}: {want} channels of 32-bit float"
        );
        let _ = std::fs::remove_file(&out);
    }
}

/// Every corruption `verify` catches also reaches the object output.
///
/// The audit flipped 120 single bits in a JOC stream. `verify` reported all
/// 120; `decode --format damf` produced Atmos objects and object metadata with
/// no diagnostic and exit 0 on 99 of them. Those 99 sites are recorded in the
/// audit evidence and are replayed here: not one of them may decode to a silent
/// success again.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn corrupted_joc_never_decodes_to_a_silent_success() {
    let media = media_dir();
    let source = media.join("clips").join("title-171-joc-head.ec3");
    require(&source);
    let sites: Value = serde_json::from_slice(
        &std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../docs/audit/evidence/09-01-fuzz-joc.json"),
        )
        .expect("the audit's fuzz evidence"),
    )
    .expect("fuzz evidence is JSON");
    let sites = sites["flip_sites"].as_array().expect("flip sites");
    assert_eq!(sites.len(), 99, "the 99 silently accepted corruptions");

    // The campaign ran on the first 400 000 bytes of the clip, which end 640
    // bytes into frame 131 of 3 072 bytes, so every trial exited 7 whatever the
    // flip. The replay takes the 130 whole frames before that, which hold every
    // recorded site, and first checks that they decode clean: otherwise no flip
    // could be told from the cut.
    let mut base = std::fs::read(&source).expect("read the clip");
    base.truncate(130 * 3072);
    let dir = std::env::temp_dir();
    let mutated = dir.join("oadec-fuzz-gate.ec3");
    let out = dir.join("oadec-fuzz-gate");
    std::fs::write(&mutated, &base).expect("write the clean prefix");
    let clean = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "damf", "-o"])
        .arg(&out)
        .arg(&mutated)
        .output()
        .expect("run oadec decode");
    assert!(
        clean.status.success(),
        "the unflipped prefix does not decode clean: {}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let mut silent = Vec::new();
    for site in sites {
        let offset = site["offset"].as_u64().expect("offset") as usize;
        let bit = site["bit"].as_u64().expect("bit");
        assert!(
            offset < base.len(),
            "site {offset} lies past the clean prefix"
        );
        let mut data = base.clone();
        data[offset] ^= 1 << bit;
        std::fs::write(&mutated, &data).expect("write the mutated clip");
        let res = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "--format", "damf", "-o"])
            .arg(&out)
            .arg(&mutated)
            .output()
            .expect("run oadec decode");
        let log = String::from_utf8_lossy(&res.stderr);
        assert!(
            !log.contains("panicked"),
            "offset {offset} bit {bit} panicked: {log}"
        );
        if res.status.success() {
            silent.push(format!("offset {offset} bit {bit}"));
        }
    }
    let _ = std::fs::remove_file(&mutated);
    for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
        let _ = std::fs::remove_file(dir.join(format!("oadec-fuzz-gate{ext}")));
    }
    assert!(
        silent.is_empty(),
        "{} corruptions still decode to a clean exit: {}",
        silent.len(),
        silent.join(", ")
    );
}

/// The merged channels carry the signals that were authored into them.
///
/// Every earlier check of the dependent-substream channel map compared oadec
/// against another decoder, which can only show that two implementations agree.
/// `clips/ddp71-tones.ec3` is a Dolby Digital Plus 7.1 stream Dolby's own
/// encoder made from eight tones, one per channel, at -20 dBFS. A channel that
/// ends up in the wrong slot cannot hide behind agreement here: it arrives
/// carrying the wrong frequency.
///
/// The tones are listed in the order the encoder reads an eight-channel WAV,
/// which is not the order the WAVE channel mask implies -- DEE takes the fifth
/// and sixth channels as the side pair and the seventh and eighth as the back
/// pair, and does the same with the mask set to zero.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_merged_channels_carry_the_tones_they_were_authored_with() {
    /// Level in dBFS of a tone at `hz`, by projection onto a windowed complex
    /// exponential. A window whose length is not a whole number of periods
    /// still reads the level correctly; the window is what makes that true.
    fn tone_dbfs(x: &[f64], hz: f64) -> f64 {
        use std::f64::consts::PI;
        let n = x.len();
        let (mut re, mut im, mut wsum) = (0.0, 0.0, 0.0);
        for (i, &v) in x.iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos();
            let p = 2.0 * PI * hz * i as f64 / 48_000.0;
            re += v * w * p.cos();
            im -= v * w * p.sin();
            wsum += w;
        }
        let a = (re * re + im * im).sqrt() / (wsum / 2.0);
        20.0 * a.max(1e-12).log10()
    }

    // interchange order: L R C LFE Lrs Rrs Ls Rs, and the tone each carries
    const EXPECTED: [(&str, f64); 8] = [
        ("L", 400.0),
        ("R", 630.0),
        ("C", 1000.0),
        ("LFE", 55.0),
        ("Lrs", 4000.0),
        ("Rrs", 6300.0),
        ("Ls", 1600.0),
        ("Rs", 2500.0),
    ];

    let media = media_dir();
    let file = media.join("clips/ddp71-tones.ec3");
    require(&file);

    let out = std::env::temp_dir().join("oadec-ddp71-tones.f32");
    let run = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "pcm", "--order", "interchange", "-o"])
        .arg(&out)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(
        matches!(run.status.code(), Some(0) | Some(7)),
        "the 7.1 stream did not decode: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let bytes = std::fs::read(&out).expect("decoded pcm");
    let _ = std::fs::remove_file(&out);
    let samples: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect();
    assert_eq!(
        samples.len() % 8,
        0,
        "the decode is not eight channels wide"
    );
    let frames = samples.len() / 8;
    assert!(
        frames > 48_000 * 5,
        "the clip is too short: {frames} frames"
    );

    // a window well inside the encode, so that no start-up transient is in it
    let (start, len) = (48_000, 48_000 * 4);
    for (ch, (name, hz)) in EXPECTED.iter().enumerate() {
        let x: Vec<f64> = (start..start + len)
            .map(|i| f64::from(samples[i * 8 + ch]))
            .collect();
        let own = tone_dbfs(&x, *hz);
        let other = EXPECTED
            .iter()
            .filter(|(_, f)| f != hz)
            .map(|(_, f)| tone_dbfs(&x, *f))
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            (own - -20.0).abs() < 1.0,
            "channel {ch} ({name}) carries its own tone at {own:.1} dBFS, not -20"
        );
        assert!(
            own - other > 60.0,
            "channel {ch} ({name}) is only {:.1} dB above the loudest tone that \
             belongs to another channel, so the merge may have placed it wrong",
            own - other
        );
    }
}

/// The frame groups of an E-AC-3 stream: each independent frame with the
/// dependent frames that follow it, cut at the sizes their headers give.
fn frame_groups(data: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut groups: Vec<Vec<&[u8]>> = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let header = oadec_eac3::FrameHeader::parse(&data[at..]).expect("a syncframe header");
        let frame = &data[at..at + header.frame_bytes];
        if header.stream_type == oadec_eac3::StreamType::Dependent {
            groups
                .last_mut()
                .expect("a dependent frame follows an independent one")
                .push(frame);
        } else {
            groups.push(vec![frame]);
        }
        at += header.frame_bytes;
    }
    groups
}

/// The interleaved samples of a 32-bit float WAVE file, with its channel count.
fn wav_f32(path: &Path) -> (Vec<f32>, usize) {
    let b = std::fs::read(path).expect("wav");
    assert_eq!(&b[..4], b"RIFF", "{} is not a WAVE file", path.display());
    let (mut at, mut channels) = (12, 0);
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let size = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = at + 8;
        if id == b"fmt " {
            channels = usize::from(u16::from_le_bytes([b[body + 2], b[body + 3]]));
        } else if id == b"data" {
            let end = b.len().min(body + size);
            let samples = b[body..end]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect();
            return (samples, channels);
        }
        at = body + size + (size & 1);
    }
    panic!("{} has no data chunk", path.display());
}

/// A substream repeated inside one frame group is counted, and the programme
/// still arrives whole.
///
/// Clause E.1.3.1.2 gives each substream one frame in a group. A second
/// dependent frame with the same substream id used to reach that substream's
/// decoder as its next frame and be queued against the group a second time.
/// Delivery takes one frame per substream per group, so the spare frame stayed
/// at the head of the queue, no later group could match it, and every group
/// after the first waited for an end of stream that did not release them
/// either. The decode wrote one group of 375 and exited 0.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_duplicated_dependent_frame_is_counted_and_delivery_continues() {
    let media = media_dir();
    let source = media.join("clips/ddp71-tones.ec3");
    require(&source);
    let data = std::fs::read(&source).expect("read the clip");
    let groups = frame_groups(&data);
    assert_eq!(groups.len(), 375);
    assert!(
        groups.iter().all(|g| g.len() == 2),
        "every group of the clip is one independent and one dependent frame"
    );

    let dir = std::env::temp_dir().join(format!("oadec-repeated-dependent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let repeated = dir.join("repeated.ec3");
    let mut malformed = Vec::with_capacity(data.len() * 3 / 2);
    for g in &groups {
        malformed.extend_from_slice(g[0]);
        malformed.extend_from_slice(g[1]);
        malformed.extend_from_slice(g[1]);
    }
    std::fs::write(&repeated, &malformed).expect("write the malformed stream");

    let decode = |input: &Path, name: &str| {
        let out = dir.join(name);
        let run = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "--format", "wav", "-o"])
            .arg(&out)
            .arg(input)
            .output()
            .expect("run oadec decode");
        let (pcm, channels) = wav_f32(&out);
        (run, pcm, channels)
    };
    let (clean, reference, width) = decode(&source, "original.wav");
    assert_eq!(
        clean.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    assert_eq!(width, 8);

    let (run, pcm, channels) = decode(&repeated, "repeated.wav");
    let log = String::from_utf8_lossy(&run.stderr);
    assert_eq!(channels, 8, "{log}");
    assert_eq!(
        pcm.len() / 8,
        reference.len() / 8,
        "samples per channel delivered (exit {:?}): {log}",
        run.status.code()
    );
    assert_eq!(run.status.code(), Some(7), "{log}");
    assert!(
        log.contains("integrity: 375 substream frames repeated within one group"),
        "{log}"
    );
    // the repeats never reached a decoder, so every channel is the clean
    // decode's to the bit, the core's with the rest
    for (ch, name) in ["L", "R", "C", "LFE", "Lrs", "Rrs", "Ls", "Rs"]
        .iter()
        .enumerate()
    {
        assert!(
            pcm.iter()
                .skip(ch)
                .step_by(8)
                .eq(reference.iter().skip(ch).step_by(8)),
            "{name} differs from the decode of the well-formed stream"
        );
    }

    let report = verify_json(&repeated);
    assert_eq!(
        nonzero_failures(&report),
        ["duplicate_substream_frames=375"]
    );
    assert_eq!(report["frames"].as_u64(), Some(375), "groups delivered");
    assert_eq!(report["dependent_frames"].as_u64(), Some(750));
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// A dependent substream that stops mid-stream holds its last group back no
/// longer than the pending window, and every group is delivered.
///
/// A decoder releases a frame only once it has seen what follows it -- one
/// frame for enhanced coupling, 1 023 samples for transient pre-noise
/// processing -- so the last frame of a substream that stops arriving stays
/// inside its decoder. Its group used to wait for the end of the stream, and
/// every later group waited behind it with its decoded audio in memory: here
/// the whole second half of the clip. The substream is now flushed once
/// `MAX_PENDING_GROUPS` groups wait, which is a fault of its own, and the
/// groups without it are the layout change they always were.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_dependent_substream_that_disappears_does_not_stall_delivery() {
    let media = media_dir();
    let source = media.join("clips/ddp71-tones.ec3");
    require(&source);
    let data = std::fs::read(&source).expect("read the clip");
    let groups = frame_groups(&data);
    assert_eq!(groups.len(), 375);
    let half = groups.len() / 2;

    let dir =
        std::env::temp_dir().join(format!("oadec-vanishing-dependent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let cut = dir.join("cut.ec3");
    let mut malformed = Vec::with_capacity(data.len());
    for (i, g) in groups.iter().enumerate() {
        malformed.extend_from_slice(g[0]);
        if i < half {
            malformed.extend_from_slice(g[1]);
        }
    }
    std::fs::write(&cut, &malformed).expect("write the malformed stream");

    let decode = |input: &Path, name: &str| {
        let out = dir.join(name);
        let run = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "--format", "wav", "-o"])
            .arg(&out)
            .arg(input)
            .output()
            .expect("run oadec decode");
        let (pcm, channels) = wav_f32(&out);
        (run, pcm, channels)
    };
    let (clean, reference, _) = decode(&source, "original.wav");
    assert_eq!(
        clean.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );

    let (run, pcm, channels) = decode(&cut, "cut.wav");
    let log = String::from_utf8_lossy(&run.stderr);
    assert_eq!(channels, 8, "{log}");
    assert_eq!(
        pcm.len(),
        reference.len(),
        "every group is delivered: {log}"
    );
    assert_eq!(run.status.code(), Some(7), "{log}");

    let report = verify_json(&cut);
    assert_eq!(report["frames"].as_u64(), Some(375), "groups delivered");
    let window = report["max_pending_groups"]
        .as_u64()
        .expect("the pending window is reported");
    assert!(
        window <= oadec_eac3::MAX_PENDING_GROUPS as u64,
        "{window} groups waited at once, past the window of {}",
        oadec_eac3::MAX_PENDING_GROUPS
    );
    assert!(
        log.contains("1 substreams flushed after they stopped supplying frames"),
        "{log}"
    );
    assert_eq!(
        nonzero_failures(&report),
        ["layout_changes=188", "stalled_substreams=1"]
    );

    // interchange order: L, R, C and the LFE come from the independent
    // substream all the way through, the rest from the dependent one for as
    // long as it lasted
    let frames = pcm.len() / 8;
    let lasted = half * 1536;
    for (ch, name) in ["L", "R", "C", "LFE", "Lrs", "Rrs", "Ls", "Rs"]
        .iter()
        .enumerate()
    {
        let n = if ch < 4 { frames } else { lasted };
        assert!(
            pcm.iter()
                .skip(ch)
                .step_by(8)
                .take(n)
                .eq(reference.iter().skip(ch).step_by(8).take(n)),
            "{name} differs from the decode of the well-formed stream in its first {n} samples"
        );
    }
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// Interleaved samples of a CAF file, as `f64` in −1..1, with its channel
/// count. The DAMF audio this decoder writes is 24-bit; Dolby's raw object
/// dump is headerless 32-bit float.
fn caf(path: &std::path::Path) -> (Vec<f64>, usize) {
    let b = std::fs::read(path).expect("caf");
    assert_eq!(&b[..4], b"caff", "{} is not a CAF", path.display());
    let (mut at, mut channels, mut bits) = (8usize, 0usize, 0usize);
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
            bits = u32::from_be_bytes(b[body + 28..body + 32].try_into().unwrap()) as usize;
        } else if kind == b"data" {
            let start = body + 4; // mEditCount
            let bytes = bits / 8;
            let n = (b.len().min(body + len) - start) / bytes;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let o = start + i * bytes;
                let v = match bytes {
                    3 => {
                        // CAF is big-endian unless mFormatFlags says otherwise
                        let raw =
                            i32::from(b[o]) << 16 | i32::from(b[o + 1]) << 8 | i32::from(b[o + 2]);
                        let signed = if raw & 0x80_0000 != 0 {
                            raw - 0x100_0000
                        } else {
                            raw
                        };
                        f64::from(signed) / 8_388_608.0
                    }
                    4 => f64::from(f32::from_le_bytes(b[o..o + 4].try_into().unwrap())),
                    _ => panic!("{bits} bits per sample is not handled"),
                };
                out.push(v);
            }
            return (out, channels);
        }
        at = body + len;
    }
    panic!("{} has no data chunk", path.display());
}

fn floats(path: &std::path::Path) -> Vec<f64> {
    std::fs::read(path)
        .expect("raw floats")
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(|c| f64::from(f32::from_le_bytes(c)))
        .collect()
}

fn sdr(reference: &[f64], test: &[f64], ch: usize, n: usize, width: usize) -> f64 {
    let (mut r, mut e) = (0.0, 0.0);
    for i in 0..n {
        let a = reference[i * width + ch];
        let d = test[i * width + ch] - a;
        r += a * a;
        e += d * d;
    }
    if e == 0.0 {
        200.0
    } else {
        10.0 * (r.max(1e-30) / e.max(1e-30)).log10()
    }
}

/// The steep switch point, on a stream where the branch under test is the rule.
///
/// The six titles that settled defect 4 carry steep objects in two to four per
/// cent of their object updates, so the measurement is always a handful of
/// frames against a clip. `clips/joc-onset-steep.ec3` was authored here to be
/// different: eight objects arriving out of silence mid-file make Dolby's
/// encoder write steep for 1 410 of its 4 695 object updates. A sweep every
/// half frame gives fifteen and teleporting between corners gives forty-five,
/// all three of those in the first frames — so it is the arrival of level, not
/// movement, that this encoder answers with the steep branch.
///
/// Against Dolby's decode of that stream, the reading this decoder uses has to
/// beat the one clause 6.6.5 prints, on every element that carries audio.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_steep_switch_is_measured_where_the_branch_is_the_common_case() {
    let media = media_dir();
    let file = media.join("clips/joc-onset-steep.ec3");
    let dolby = media.join("ref-drp/joc/joc-onset-steep.f32");
    require(&file);
    assert!(
        dolby.exists(),
        "{} is missing, so the reading cannot be judged",
        dolby.display()
    );

    let mut ours = Vec::new();
    for (tag, args) in [
        ("measured", &[][..]),
        ("printed", &["--steep-as-printed"][..]),
    ] {
        let base = std::env::temp_dir().join(format!("oadec-steep-{tag}"));
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "--format", "damf", "--no-bed-conform"])
            .args(args)
            .arg("-o")
            .arg(&base)
            .arg(&file)
            .output()
            .expect("run oadec decode");
        assert!(
            matches!(out.status.code(), Some(0) | Some(7)),
            "the {tag} reading did not decode: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (samples, channels) = caf(&base.with_extension("atmos.audio"));
        assert_eq!(
            channels, 16,
            "the object programme is not sixteen elements wide"
        );
        ours.push(samples);
        for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
            let _ =
                std::fs::remove_file(std::env::temp_dir().join(format!("oadec-steep-{tag}{ext}")));
        }
    }
    let reference = floats(&dolby);
    let n = (reference.len() / 16)
        .min(ours[0].len() / 16)
        .min(ours[1].len() / 16);
    assert!(n > 48_000 * 5, "only {n} frames to compare");

    let mut compared = 0;
    for ch in 0..16 {
        if (0..n).all(|i| reference[i * 16 + ch] == 0.0) {
            continue;
        }
        let measured = sdr(&reference, &ours[0], ch, n, 16);
        let printed = sdr(&reference, &ours[1], ch, n, 16);
        assert!(
            measured > printed + 1.0,
            "element {ch}: the reading in use is {measured:.2} dB from Dolby and the printed one \
             {printed:.2}, so the correction of defect 4 is not showing where it should"
        );
        compared += 1;
    }
    assert!(compared >= 4, "only {compared} elements carried audio");
}

/// A title Dolby's object mode refuses still has something to check it against.
///
/// That mode opens 105 of the library's 194 object presentations and refuses
/// 89, so for nearly half of them Dolby's decoder cannot be the reference. An
/// independent one can: TrueHD is lossless and presentation 3 carries the
/// objects as coded channels, so two correct decoders must produce the same
/// bytes. All 89 refused titles were compared that way and all 89 matched;
/// `clips/thd-refused-title-017.thd` is one of them, kept with the reference beside
/// it so the agreement is a gate rather than a measurement taken once.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_title_dolby_will_not_open_still_has_a_reference() {
    let media = media_dir();
    let file = media.join("clips/thd-refused-title-017.thd");
    let reference = media.join("ref-truehdd/refused/thd-refused-title-017.atmos.audio");
    require(&file);
    assert!(
        reference.exists(),
        "{} is missing, so nothing checks this title",
        reference.display()
    );

    let base = std::env::temp_dir().join("oadec-refused-title-017");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args([
            "decode",
            "-p",
            "3",
            "--format",
            "damf",
            "--no-bed-conform",
            "-o",
        ])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(
        matches!(out.status.code(), Some(0) | Some(7)),
        "the refused title did not decode: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let audio = base.with_extension("atmos.audio");
    let ours = std::fs::read(&audio).expect("decoded object audio");
    let theirs = std::fs::read(&reference).expect("reference object audio");
    for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
        let _ = std::fs::remove_file(
            std::env::temp_dir().join(format!("oadec-refused-title-017{ext}")),
        );
    }
    assert_eq!(
        ours.len(),
        theirs.len(),
        "the object audio is {} bytes and the reference is {}",
        ours.len(),
        theirs.len()
    );
    let differing = ours.iter().zip(&theirs).filter(|(a, b)| a != b).count();
    assert_eq!(
        differing,
        0,
        "{differing} of {} bytes differ from the independent decoder's output",
        ours.len()
    );
}

/// A 96 kHz TrueHD disc track decodes byte for byte like one at 48 kHz.
///
/// Every TrueHD file this project had measured was 48 kHz, so
/// `FormatInfo::samples_per_au` had only ever returned 40 and the doubled-rate
/// branch had never run on real material. The first 96 kHz clip went with the
/// old work directory; since 2026-11-10 it is the first 30 s of another UHD
/// disc track at 96 kHz, 7.1 in three substreams as the first one was, and an
/// independent decoder's output is kept beside it.
///
/// The reference is `truehdd`'s, in the stream's own channel order, which is why
/// the decode asks for `--order stream`: the two orders differ for 7.1, side and
/// back changing places, and this test is about samples rather than ordering.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn ninety_six_kilohertz_decodes_byte_for_byte_like_forty_eight() {
    let media = media_dir();
    let file = media.join("clips/thd-96k-disc.thd");
    require(&file);

    // 30 s at 96 kHz, and the access unit holds twice what it holds at 48
    let info = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("info")
        .arg(&file)
        .output()
        .expect("run oadec info");
    assert!(info.status.success(), "info failed on the 96 kHz clip");
    let text = String::from_utf8_lossy(&info.stdout);
    assert!(
        text.contains("96000 Hz, 80 samples per access unit"),
        "the rate or the sample count is not what the major sync says:\n{text}"
    );

    for (presentation, channels) in [(0, 2usize), (1, 6), (2, 8)] {
        let reference = media.join(format!(
            "ref-truehdd/hires/thd-96k-disc-p{presentation}.pcm"
        ));
        assert!(
            reference.exists(),
            "{} is missing, so nothing checks this presentation",
            reference.display()
        );
        let out_path = std::env::temp_dir().join(format!("oadec-96k-p{presentation}.pcm"));
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "-p"])
            .arg(presentation.to_string())
            .args(["--format", "pcm", "--order", "stream", "-o"])
            .arg(&out_path)
            .arg(&file)
            .output()
            .expect("run oadec decode");
        assert!(
            out.status.success(),
            "presentation {presentation} did not decode: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let ours = std::fs::read(&out_path).expect("decoded pcm");
        let theirs = std::fs::read(&reference).expect("reference pcm");
        let _ = std::fs::remove_file(&out_path);

        // 30 s x 96 000 samples x the channels x three bytes
        assert_eq!(
            ours.len(),
            2_880_000 * channels * 3,
            "presentation {presentation} is {} bytes, not 30 s of {channels} channels",
            ours.len()
        );
        let differing = ours.iter().zip(&theirs).filter(|(a, b)| a != b).count();
        assert_eq!(
            (ours.len(), differing),
            (theirs.len(), 0),
            "presentation {presentation} differs from the independent decoder"
        );
    }
}

/// The two commands must not disagree about the same file.
///
/// Seven of 144 TrueHD Atmos titles open with an object element that declares more
/// bytes than its payload holds. This test used to hold that as a fault, exit 7 from
/// every command, on the reading that the payload was cut short: `truehdd` warns about
/// the same element. Its warning is the same size check, though, and the content is all
/// there: less than a byte of zero fill follows the element, which `oamd` counts, and
/// `truehdd` reads the same events from it. It is the size that is stale. So the stream
/// is clean, the first events reach the output, and `verify` says what it saw.
///
/// The fixture is two seconds off the head of one such title, which is enough because
/// the element is in access unit 0.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_first_payload_with_a_stale_size_is_read_and_reported() {
    let media = media_dir();
    let file = media.join("clips/thd-stale-element-size.thd");
    require(&file);

    let verify = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .arg("verify")
        .arg(&file)
        .output()
        .expect("run oadec verify");
    let verify_text = String::from_utf8_lossy(&verify.stdout).to_string();
    assert_eq!(verify.status.code(), Some(0), "{verify_text}");
    assert!(
        verify_text.contains("declare a size that is not theirs"),
        "verify did not say what it saw:\n{verify_text}"
    );
    assert!(
        verify_text.contains("Object metadata:"),
        "verify stopped reporting the object-metadata tally"
    );

    let oamd = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["oamd", "--json"])
        .arg(&file)
        .output()
        .expect("run oadec oamd");
    assert_eq!(oamd.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&oamd.stdout).expect("oamd --json");
    assert_eq!(report["parse_errors"], 0);
    assert_eq!(
        report["padding_long"], 0,
        "more than fill after the element"
    );
    assert_eq!(report["padding_nonzero"], 0, "fill that is not fill");
    assert!(report["size_mismatches"].as_u64().unwrap() >= 1, "{report}");

    let base = std::env::temp_dir().join(format!("oadec-stale-size-{}", std::process::id()));
    let decode = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-p", "3", "--format", "damf", "-o"])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert_eq!(
        decode.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&decode.stderr)
    );
    let metadata = std::fs::read_to_string(format!("{}.atmos.metadata", base.display()))
        .expect("the metadata was written");
    for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
        let _ = std::fs::remove_file(format!("{}{ext}", base.display()));
    }
    // the state of the first payload is in the output, from within its first block
    let first = metadata
        .lines()
        .find_map(|l| l.trim().strip_prefix("samplePos: "))
        .and_then(|v| v.parse::<u64>().ok())
        .expect("an event");
    assert!(first < 64, "the first event is at sample {first}");

    let pcm = std::env::temp_dir().join(format!("oadec-stale-size-{}.pcm", std::process::id()));
    let wav = std::env::temp_dir().join(format!("oadec-stale-size-{}.wav", std::process::id()));
    for (format, target) in [("pcm", &pcm), ("wav", &wav)] {
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "-p", "2", "--format", format, "-o"])
            .arg(target)
            .arg(&file)
            .output()
            .expect("run oadec decode");
        assert_eq!(
            out.status.code(),
            Some(0),
            "decode --format {format}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args([
            "compare",
            "-p",
            "2",
            "--reference-format",
            "s24le",
            "--reference",
        ])
        .arg(&pcm)
        .arg(&file)
        .output()
        .expect("run oadec compare");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let _ = std::fs::remove_file(&pcm);
    let _ = std::fs::remove_file(&wav);
    assert!(text.contains("result: BIT-EXACT"), "{text}");
    assert_eq!(out.status.code(), Some(0), "{text}");
}

/// The matrix alignment, asked of a clip it was never fitted on.
///
/// `MATRIX_ALIGN` has no clause behind it. Clause 6.6.6 pairs matrix slot `ts`
/// with subband slot `ts` and never mentions that the analysis bank the decoder
/// runs is not the one the encoder ran, so there is no normative value. It was
/// measured instead, swept against Dolby's object decoder on three titles, and
/// the operator on the lowest subband has since accounted for the number: ten
/// slots is what that filter delays by.
///
/// It is guarded the way a measured number has to be: differentially, against
/// another decoder. This is the second such guard and the independent one. The
/// clip is a real web stream cut clean from its head, carrying 480 steep
/// objects, and it played no part in fitting the constant.
///
/// The assertion is an ordering, not a threshold: the value in use must score
/// better against Dolby than either neighbouring slot. Nothing is tuned, and if
/// the override below ever stopped working all three decodes would be identical
/// and the strict comparison would fail rather than pass quietly.
///
/// The alignment is the delay of the operator on the lowest subband, so the
/// decoder as it stands holds no matrix back and has none to bring forward. The
/// neighbours are asked of the same operator with an empty tap either side: a
/// slot more of hold, which leaves a slot either way to put the matrices, and
/// which with its own lag is the decoder as it stands, so that is asserted too.
/// When written the alignment in use scored 46,18 dB on the mean of ten
/// elements, one slot early 42,01 and one slot late 41,79.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_matrix_alignment_is_the_best_one_on_a_clip_it_was_not_fitted_on() {
    let media = media_dir();
    let file = media.join("clips/joc-steep-title-177.ec3");
    let dolby = media.join("ref-drp/joc/joc-steep-title-177.f32");
    require(&file);
    assert!(
        dolby.exists(),
        "{} is missing, so the alignment cannot be judged",
        dolby.display()
    );
    let reference = floats(&dolby);

    let mut taps = vec![oadec_joc::Complex::default()];
    taps.extend(oadec_joc::operator());
    taps.push(oadec_joc::Complex::default());
    let held = std::env::temp_dir().join(format!("oadec-align-{}.txt", std::process::id()));
    let text: String = taps
        .iter()
        .map(|t| format!("{:?} {:?}\n", t.re, t.im))
        .collect();
    std::fs::write(&held, text).expect("write the operator");

    // `MATRIX_ALIGN` has one consumer, the default of the lag, so moving the
    // lag moves the alignment without touching the source
    let score = |lag: Option<usize>| -> (f64, usize, Vec<f64>) {
        let tag = lag.map_or_else(|| "default".to_string(), |l| l.to_string());
        let base = std::env::temp_dir().join(format!("oadec-align-{tag}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oadec"));
        cmd.args(["decode", "--format", "damf", "--no-bed-conform", "-o"])
            .arg(&base)
            .arg(&file);
        if let Some(lag) = lag {
            cmd.arg("--joc-low-fir")
                .arg(&held)
                .args(["--joc-lag", &lag.to_string()]);
        }
        let out = cmd.output().expect("run oadec decode");
        assert!(
            matches!(out.status.code(), Some(0) | Some(7)),
            "the {tag} alignment did not decode: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (ours, channels) = caf(&base.with_extension("atmos.audio"));
        for ext in [".atmos", ".atmos.metadata", ".atmos.audio"] {
            let _ =
                std::fs::remove_file(std::env::temp_dir().join(format!("oadec-align-{tag}{ext}")));
        }
        assert_eq!(
            channels, 16,
            "the object programme is not sixteen elements wide"
        );

        let n = (reference.len() / 16).min(ours.len() / 16);
        assert!(n > 48_000 * 5, "only {n} frames to compare");
        let mut total = 0.0;
        let mut counted = 0usize;
        for ch in 0..16 {
            if (0..n).all(|i| reference[i * 16 + ch] == 0.0) {
                continue;
            }
            total += sdr(&reference, &ours, ch, n, 16);
            counted += 1;
        }
        assert!(counted >= 4, "only {counted} elements carried audio");
        (total / counted as f64, counted, ours)
    };

    // the neighbours are derived from the constant rather than written down, so
    // the comparison stays "this value beats the slots either side of it" even
    // if the value is ever re-measured. That is not circular: the constant picks
    // which three alignments to try, and Dolby's output picks the winner
    let lag_of_the_longer = oadec_joc::LOW_DELAY + 1 - oadec_joc::MATRIX_ALIGN;
    let (in_use, elements, as_it_stands) = score(None);
    let (same, _, with_the_longer) = score(Some(lag_of_the_longer));
    let (one_slot_late, _, _) = score(Some(lag_of_the_longer - 1));
    let (one_slot_early, _, _) = score(Some(lag_of_the_longer + 1));
    let _ = std::fs::remove_file(&held);

    assert!(
        as_it_stands == with_the_longer,
        "an empty tap either side of the operator, with the lag that goes with it, is not the \
         decoder as it stands ({in_use:.2} dB against {same:.2}), so the neighbours it gives \
         are not neighbours of the alignment in use"
    );
    assert!(
        in_use > one_slot_early && in_use > one_slot_late,
        "over {elements} elements the alignment in use scores {in_use:.2} dB against Dolby, \
         one slot early {one_slot_early:.2} and one slot late {one_slot_late:.2}; the fitted \
         value is no longer the best one and the constant needs re-measuring, not a nudge"
    );
}

/// A plain low pass: four box cars of 128 samples one after another, which has
/// a null at every multiple of 375 Hz and is more than 50 dB down between them.
/// Nothing of the decoder's own filter bank is in it.
fn below_the_first_subband(x: &[f64]) -> Vec<f64> {
    let mut y = x.to_vec();
    for _ in 0..4 {
        let mut sum = 0.0;
        let mut out = Vec::with_capacity(y.len());
        for i in 0..y.len() {
            sum += y[i];
            if i >= 128 {
                sum -= y[i - 128];
            }
            out.push(sum / 128.0);
        }
        y = out;
    }
    y
}

/// The objects of a clip against the objects Dolby's decoder wrote for it,
/// with our dither left out: the worst object below 375 Hz, how many objects
/// carry anything there, and the LFE over the whole band where the clip has
/// one. A ratio is Dolby's signal to the difference from ours, in dB, from two
/// seconds in: the start of a decode is two decoders coming out of silence
/// their own way.
fn objects_against_dolby(media: &Path, clip: &str, dump: &str) -> (f64, usize, Option<f64>) {
    let file = media.join(clip);
    require(&file);
    let dolby = media.join(dump);
    assert!(
        dolby.exists(),
        "{} is missing, so the objects of {clip} cannot be judged",
        dolby.display()
    );
    let reference = floats(&dolby);
    // two tests ask this at once, each of clips of its own
    let stem = file.file_stem().and_then(|s| s.to_str()).expect("a name");
    let base = std::env::temp_dir().join(format!("oadec-objects-{stem}-{}", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args([
            "decode",
            "--format",
            "damf",
            "--no-bed-conform",
            "--no-dither",
            "-o",
        ])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(
        matches!(out.status.code(), Some(0) | Some(7)),
        "{clip} did not decode: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (ours, channels) = caf(&base.with_extension("atmos.audio"));
    for ext in ["atmos", "atmos.metadata", "atmos.audio"] {
        let _ = std::fs::remove_file(base.with_extension(ext));
    }
    assert_eq!(
        reference.len() % channels,
        0,
        "{dump} is not rows of {channels}"
    );
    let n = (reference.len() / channels).min(ours.len() / channels);
    let (from, to) = (2 * 48_000, n - 24_000);
    assert!(to > from + 5 * 48_000, "{clip}: only {n} rows to compare");
    let ratio = |theirs: &[f64], apart: &[f64]| -> Option<f64> {
        let level: f64 = theirs[from..to].iter().map(|v| v * v).sum::<f64>();
        // under -90 dBFS there is nothing to be judged on
        if level / ((to - from) as f64) < 1e-9 {
            return None;
        }
        let left: f64 = apart[from..to].iter().map(|v| v * v).sum::<f64>();
        Some(10.0 * (level / left.max(1e-300)).log10())
    };
    let channel = |ch: usize| -> (Vec<f64>, Vec<f64>) {
        let theirs: Vec<f64> = (0..n).map(|i| reference[i * channels + ch]).collect();
        let apart = (0..n)
            .map(|i| ours[i * channels + ch] - theirs[i])
            .collect();
        (theirs, apart)
    };

    // element 0 is the LFE, which comes of the core and goes through nothing of JOC
    let (theirs, apart) = channel(0);
    let lfe = ratio(&theirs, &apart);
    let mut worst = f64::INFINITY;
    let mut judged = 0usize;
    for ch in 1..channels {
        let (theirs, apart) = channel(ch);
        if let Some(db) = ratio(
            &below_the_first_subband(&theirs),
            &below_the_first_subband(&apart),
        ) {
            worst = worst.min(db);
            judged += 1;
        }
    }
    (worst, judged, lfe)
}

/// The lowest band of the objects, held to Dolby's.
///
/// Downmix configurations 3 and 4 hand the surround pair over with a 90-degree
/// phase shift that the standard never describes, and in the lowest subband
/// taking it back out is a filter across time slots that no clause gives
/// (`crates/oadec-joc/src/quadrature.rs`). Its 21 taps were measured on
/// Dolby's decoder, on streams of a library that are not in this suite. Here
/// they are asked of five others: four titles of the object gate and the web
/// stream of the alignment guard.
///
/// The measure is the worst object of a clip, below 375 Hz, with our dither
/// left out: Dolby's object against the difference to ours, both through a
/// plain low pass. With the filter the decoder had before the measurement the
/// five clips stood at 34,9 to 38,7 dB; when written they stand at 104,7 to
/// 123,3. The bar is far under what they reach and far over what the filter
/// before reached, or a shorter one does: 19 of the 21 taps leave 62 dB at the
/// median of the streams they were measured on.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_lowest_band_of_the_objects_is_the_one_dolby_writes() {
    let media = media_dir();
    for (clip, dump) in [
        (
            "clips/title-017-web-head.ec3",
            "ref-oar/title-017-web-obj.f32",
        ),
        (
            "clips/title-108-joc-head.ec3",
            "ref-oar/title-108-joc-head-obj.f32",
        ),
        (
            "clips/title-179-joc-head.ec3",
            "ref-oar/title-179-joc-obj.f32",
        ),
        (
            "clips/title-157-joc1024-head.ec3",
            "ref-oar/title-157-joc1024-obj.f32",
        ),
        (
            "clips/joc-steep-title-177.ec3",
            "ref-drp/joc/joc-steep-title-177.f32",
        ),
    ] {
        let (worst, judged, _) = objects_against_dolby(&media, clip, dump);
        assert!(
            judged >= 4,
            "{clip}: only {judged} objects carry a lowest band"
        );
        assert!(
            worst >= 95.0,
            "{clip}: the worst of {judged} objects is {worst:.2} dB from Dolby's below 375 Hz; \
             the operator on the lowest subband is no longer the one Dolby's decoder applies"
        );
    }
}

/// The clip gain, held to Dolby's objects where it changes.
///
/// A JOC payload carries the gain the encoder took off the downmix, and the
/// standard gives it a value and no use (clause 6.3.3.2). Where Dolby's decoder
/// puts it back was read off its output: into the downmix before the objects
/// are made of it, going from the gain of the frame before to the gain of the
/// frame in a straight line over the first 256 samples of the frame. A gain
/// that is put on anywhere else, or in a step, is wrong for as long as the two
/// differ, at every change, in every band and in the LFE too.
///
/// Two clips: forty seconds of a film in which the gain takes 39 values, and
/// the clip authored for the steep switch, where it changes for one frame.
/// The measures are the worst object below 375 Hz and the LFE, which goes
/// through nothing of JOC but is given the gain. With the gain stepped where
/// the objects left the decoder the first clip stood at 25,7 dB and 48,5 for
/// its LFE, and the second at 51,4; when written they stand at 124,1 and
/// 119,9, and at 91,6.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_clip_gain_is_put_back_where_dolbys_decoder_puts_it_back() {
    let media = media_dir();
    for (clip, dump, bar, lfe_bar) in [
        (
            "clips/joc-clip-gain.ec3",
            "ref-drp/joc/joc-clip-gain.f32",
            100.0,
            Some(100.0),
        ),
        (
            "clips/joc-onset-steep.ec3",
            "ref-drp/joc/joc-onset-steep.f32",
            80.0,
            None,
        ),
    ] {
        let (worst, judged, lfe) = objects_against_dolby(&media, clip, dump);
        assert!(
            judged >= 4,
            "{clip}: only {judged} objects carry a lowest band"
        );
        assert!(
            worst >= bar,
            "{clip}: the worst of {judged} objects is {worst:.2} dB from Dolby's below 375 Hz; \
             the clip gain does not meet the objects where Dolby's decoder has it"
        );
        if let Some(lfe_bar) = lfe_bar {
            let lfe = lfe.unwrap_or_else(|| panic!("{clip}: the LFE is silent"));
            assert!(
                lfe >= lfe_bar,
                "{clip}: the LFE is {lfe:.2} dB from Dolby's; the clip gain does not meet it \
                 where Dolby's decoder has it"
            );
        }
    }
}

/// The channels of a clip against the channels Dolby's decoder wrote for it,
/// with the dither on: for every channel that carries anything, Dolby's signal
/// to the difference from ours over the whole band, in dB, from two seconds
/// in. Dolby's element leaves out the first block of a stream, so its decode
/// starts 256 samples into ours.
fn channels_against_dolby(media: &Path, clip: &str, dump: &str) -> Vec<Option<f64>> {
    let file = media.join(clip);
    require(&file);
    let dolby = media.join(dump);
    assert!(
        dolby.exists(),
        "{} is missing, so the channels of {clip} cannot be judged",
        dolby.display()
    );
    let reference = floats(&dolby);
    let stem = file.file_stem().and_then(|s| s.to_str()).expect("a name");
    let wav = std::env::temp_dir().join(format!("oadec-core-{stem}-{}.wav", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-o"])
        .arg(&wav)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(
        out.status.success(),
        "{clip} did not decode: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (ours, channels) = wav_f32(&wav);
    let _ = std::fs::remove_file(&wav);
    assert_eq!(
        reference.len() % channels,
        0,
        "{dump} is not rows of {channels}"
    );
    let n = (reference.len() / channels).min(ours.len() / channels - 256);
    let from = 2 * 48_000;
    assert!(n > from + 5 * 48_000, "{clip}: only {n} rows to compare");
    (0..channels)
        .map(|ch| {
            let (mut level, mut left) = (0.0, 0.0);
            for i in from..n {
                let theirs = reference[i * channels + ch];
                let apart = f64::from(ours[(i + 256) * channels + ch]) - theirs;
                level += theirs * theirs;
                left += apart * apart;
            }
            // under -90 dBFS there is nothing to be judged on
            (level / (n - from) as f64 >= 1e-9).then(|| 10.0 * (level / left.max(1e-300)).log10())
        })
        .collect()
}

/// The dither, held to Dolby's decode of real streams.
///
/// Where a mantissa has no bits a decoder puts a random value, and the
/// standard leaves the sequence to it, so two decoders used to agree only as
/// far down as the dither of either. Dolby's decoder draws the same values
/// every time, and they were read off what it writes (`oadec_eac3::dither`).
/// With them, a decode here is Dolby's decode wherever the two read the
/// coded coefficients alike.
///
/// Four clips, each a minute of a stream, and for each every channel that
/// carries anything, over the whole band:
///
/// - AC-3, 5.1, with coupling: the states that go on from frame to frame, the
///   coupled ones among them. With the dither this decoder had the channels
///   stood at 51,8 to 63,8 dB; when written, at 133,6 to 139,0.
/// - AC-3, 2.0, with coupling and rematrixing: 56,7 and 57,0 before; 94,6 and
///   112,4. The left is held where it is by one sample, which Dolby's decoder
///   keeps at full scale and this one writes as 1,0054.
/// - E-AC-3, 5.1: every frame seeds its dither from its own tail word. 45,2
///   to 50,8 before; 136,7 to 138,3.
/// - E-AC-3, 7.1: an independent substream that seeds every frame and a
///   dependent one that goes on from frame to frame, in one stream. 31,4 to
///   39,1 before; 105,4 to 110,3.
///
/// The references are `gst-launch-1.0 filesrc ! dlbac3parse ! dlbac3dec
/// out-ch-config=<0, 7 or 11> drc-suppress=true drc-mode=custom-0 drc-cut=0
/// drc-boost=0 drop-delay=true ! audio/x-raw,format=F32LE ! filesink` of the
/// clips (`docs/dolby-tools.md`).
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_dither_is_the_one_dolbys_decoder_draws() {
    let media = media_dir();
    for (clip, dump, bar) in [
        (
            "clips/ac3-51-coupled.ac3",
            "ref-drp/core/ac3-51-coupled.f32",
            120.0,
        ),
        (
            "clips/ac3-20-coupled.ac3",
            "ref-drp/core/ac3-20-coupled.f32",
            85.0,
        ),
        (
            "clips/eac3-51-plain.ec3",
            "ref-drp/core/eac3-51-plain.f32",
            120.0,
        ),
        (
            "clips/eac3-71-dependent.ec3",
            "ref-drp/core/eac3-71-dependent.f32",
            95.0,
        ),
    ] {
        let ratios = channels_against_dolby(&media, clip, dump);
        let judged: Vec<f64> = ratios.iter().flatten().copied().collect();
        eprintln!("{clip}: {ratios:.1?}");
        assert!(
            judged.len() >= 2,
            "{clip}: only {} channels carry anything",
            judged.len()
        );
        let worst = judged.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(
            worst >= bar,
            "{clip}: the worst of {} channels is {worst:.2} dB from Dolby's; the dither is no \
             longer the one Dolby's decoder draws",
            judged.len()
        );
    }
}

/// The dither of a channel coded with the adaptive hybrid transform, held to
/// Dolby's decode.
///
/// Such a channel takes its dither block by block, one value for a
/// coefficient without bits, and none before the transform across the blocks
/// (`oadec_eac3::dither`). The clip is 5.1 at 384 kbit/s with the transform in
/// nearly every frame. Four of its channels cannot be held to Dolby's over
/// the whole band: Dolby's decoder decorrelates the coupled region of the
/// left, the right and the surrounds of an E-AC-3 stream, and this decoder
/// does not (`docs/eac3.md`). The centre it leaves as it is, and the centre
/// stands at 72,6 dB from Dolby's where it stood at 49,8 with six values put
/// through the transform.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_hybrid_transform_channel_takes_the_dither_dolbys_decoder_gives_it() {
    let media = media_dir();
    let ratios = channels_against_dolby(
        &media,
        "ec3/title-137-head-aht384.ec3",
        "ref-drp/core/title-137-head-aht384.f32",
    );
    eprintln!("ec3/title-137-head-aht384.ec3: {ratios:.1?}");
    // the centre is the third channel of a WAVE file
    let centre = ratios[2].expect("the centre carries something");
    assert!(
        centre >= 65.0,
        "the centre is {centre:.2} dB from Dolby's; a hybrid-transform channel no longer takes \
         the dither Dolby's decoder gives it"
    );
}

/// The objects of a clip against the objects Dolby's decoder wrote for it,
/// with the dither on: for every object that carries anything, Dolby's signal
/// to the difference from ours over the whole band, in dB, from two seconds
/// in.
fn objects_with_dither_against_dolby(media: &Path, clip: &str, dump: &str) -> Vec<f64> {
    let file = media.join(clip);
    require(&file);
    let dolby = media.join(dump);
    assert!(
        dolby.exists(),
        "{} is missing, so the objects of {clip} cannot be judged",
        dolby.display()
    );
    let reference = floats(&dolby);
    let stem = file.file_stem().and_then(|s| s.to_str()).expect("a name");
    let base = std::env::temp_dir().join(format!("oadec-dither-{stem}-{}", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "damf", "--no-bed-conform", "-o"])
        .arg(&base)
        .arg(&file)
        .output()
        .expect("run oadec decode");
    assert!(
        matches!(out.status.code(), Some(0) | Some(7)),
        "{clip} did not decode: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (ours, channels) = caf(&base.with_extension("atmos.audio"));
    for ext in ["atmos", "atmos.metadata", "atmos.audio"] {
        let _ = std::fs::remove_file(base.with_extension(ext));
    }
    assert_eq!(
        reference.len() % channels,
        0,
        "{dump} is not rows of {channels}"
    );
    let n = (reference.len() / channels).min(ours.len() / channels);
    let (from, to) = (2 * 48_000, n - 24_000);
    assert!(to > from + 5 * 48_000, "{clip}: only {n} rows to compare");
    (1..channels)
        .filter_map(|ch| {
            let (mut level, mut left) = (0.0, 0.0);
            for i in from..to {
                let theirs = reference[i * channels + ch];
                let apart = ours[i * channels + ch] - theirs;
                level += theirs * theirs;
                left += apart * apart;
            }
            (level / (to - from) as f64 >= 1e-9).then(|| 10.0 * (level / left.max(1e-300)).log10())
        })
        .collect()
}

/// The objects, held to Dolby's over the whole band with the dither on.
///
/// The objects are made of the channels of the core, so what the core draws
/// for its mantissas without bits is in every object. With a dither of its
/// own this decoder's objects were Dolby's in the low bands and another noise
/// above; with Dolby's dither they are Dolby's objects.
///
/// Five clips, and for each the object in the middle of those that carry
/// anything, and the worst. With the dither this decoder had, the middle
/// object of a clip stood at 40,3 to 67,9 dB and the best object of any at
/// 75,4; when written the middle ones stand at 104,7 to 114,5 and the worst
/// of any clip at 93,0. The bars are under all that is reached and over all
/// that was.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn the_objects_are_dolbys_over_the_whole_band_with_the_dither_on() {
    let media = media_dir();
    let (middle_bar, worst_bar) = (95.0, 85.0);
    for (clip, dump) in [
        (
            "clips/title-017-web-head.ec3",
            "ref-oar/title-017-web-obj.f32",
        ),
        (
            "clips/title-108-joc-head.ec3",
            "ref-oar/title-108-joc-head-obj.f32",
        ),
        (
            "clips/title-157-joc1024-head.ec3",
            "ref-oar/title-157-joc1024-obj.f32",
        ),
        (
            "clips/joc-steep-title-177.ec3",
            "ref-drp/joc/joc-steep-title-177.f32",
        ),
        ("clips/joc-clip-gain.ec3", "ref-drp/joc/joc-clip-gain.f32"),
    ] {
        let mut ratios = objects_with_dither_against_dolby(&media, clip, dump);
        assert!(
            ratios.len() >= 4,
            "{clip}: only {} objects carry anything",
            ratios.len()
        );
        ratios.sort_by(f64::total_cmp);
        let (worst, middle) = (ratios[0], ratios[ratios.len() / 2]);
        eprintln!(
            "{clip}: middle {middle:.1}, worst {worst:.1}, of {}",
            ratios.len()
        );
        assert!(
            middle >= middle_bar && worst >= worst_bar,
            "{clip}: of {} objects the middle one is {middle:.2} dB from Dolby's and the worst \
             {worst:.2}; the dither of the core is no longer the one Dolby's decoder draws",
            ratios.len()
        );
    }
}

/// SHA-256 (FIPS 180-4) as lowercase hex, streamed over `data`, so the gate
/// below can name the audited hash without adding a dependency.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let compress = |h: &mut [u32; 8], block: &[u8]| {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    };
    let (blocks, rest) = data.as_chunks::<64>();
    for block in blocks {
        compress(&mut h, block);
    }
    let mut tail = rest.to_vec();
    tail.push(0x80);
    while tail.len() % 64 != 56 {
        tail.push(0);
    }
    tail.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in tail.as_chunks::<64>().0 {
        compress(&mut h, block);
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

#[test]
fn sha256_matches_the_known_answers() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

/// The ADM writer's default output must stay byte-identical to the file the
/// 2026-09-11 audit measured (`docs/audit/evidence/adm/adm-work-inventory.json`,
/// `work/title-137-head50m/default/title-137-head50m.wav`, 319 858 590 bytes, SHA-256
/// 5abe2e85abf13113c5075bf56ed614e2137ddf33f0ba8951562c6d16c7cce15c). None of
/// the remediation changes may touch a stream that carries no gain, no ISF, no
/// size, a 48 kHz rate and in-order events, and that is every stream of the
/// corpus. The `dbmd` chunk, the last one (545 bytes and a pad byte), carries
/// the crate version in its tool string and a checksum over the segment, so
/// two of its bytes change with every release (0.2.0 to 0.3.0 moved exactly
/// those two, the digit and the checksum, measured byte for byte). The gate
/// therefore hashes everything up to the `dbmd` payload against the audited
/// file's hash of the same prefix, and checks the payload's size and strings
/// on their own.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn title_137_head_adm_is_byte_identical_to_the_audited_file() {
    let clip = media_dir().join("clips").join("title-137-head50m.thd");
    require(&clip);
    let dir = std::env::temp_dir().join(format!("oadec-adm-gate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = dir.join("title-137-head50m");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "adm", "-o"])
        .arg(&base)
        .arg(&clip)
        .output()
        .expect("run oadec decode");
    assert_eq!(
        out.status.code(),
        Some(7),
        "the head cut ends in a truncated access unit, which is an integrity finding: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = std::fs::read(dir.join("title-137-head50m.wav")).expect("the ADM file");
    assert_eq!(bytes.len(), 319_858_590);
    let at = bytes
        .windows(4)
        .rposition(|w| w == b"dbmd")
        .expect("a dbmd chunk");
    let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
    assert_eq!(size, 545, "the dbmd payload size");
    assert_eq!(
        at + 8 + size + (size & 1),
        bytes.len(),
        "dbmd is the last chunk"
    );
    assert_eq!(&bytes[at + 8 + size..], [0u8], "the RIFF pad byte");
    let payload = &bytes[at + 8..at + 8 + size];
    let tool = format!("oadec {}", env!("CARGO_PKG_VERSION"));
    assert!(
        payload.windows(tool.len()).any(|w| w == tool.as_bytes()),
        "the dbmd tool string names this version"
    );
    assert!(
        payload
            .windows(b"Created using oadec".len())
            .any(|w| w == b"Created using oadec"),
        "the dbmd creator string"
    );
    assert_eq!(
        sha256_hex(&bytes[..at + 8]),
        "3809b77a5c05753ac45542a7766687c3bfed9c0868c7d659cf123b5a5434edc6",
        "the default ADM output of title-137-head50m changed outside the dbmd payload"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `emdf` frames an AC-3 stream the way `info` and `verify` do.
///
/// Its walk read frame headers with a parser of its own that knew only E-AC-3,
/// and an AC-3 syncframe has its CRC where E-AC-3 has the frame size: on
/// `title-171-dd51-head.ac3` the walk counted 902 frames and 902 sync errors
/// where `info` decodes 1171 frames and finds no sync error, and it exited 7.
/// The walk now frames with the verifier's framing, so the frame count is the
/// one `info` reports, the sync errors are no more than `verify` finds, and
/// an AC-3 stream holds the containers the verifier counts in it: none.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn emdf_frames_ac3_streams_as_info_and_verify_do() {
    let media = media_dir();
    for name in [
        "clips/title-171-dd51-head.ac3",
        "clips/title-137-dd20-head.ac3",
    ] {
        let file = media.join(name);
        require(&file);
        let report = |command: &str| -> Value {
            let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
                .args([command, "--json"])
                .arg(&file)
                .output()
                .unwrap_or_else(|e| panic!("run oadec {command}: {e}"));
            serde_json::from_slice(&out.stdout)
                .unwrap_or_else(|e| panic!("{name}: {command} output is not JSON ({e})"))
        };
        let info = report("info");
        let verify = verify_json(&file);
        let scan = report("emdf");
        assert_eq!(info["syntax"], "AC-3", "{name}");
        assert_eq!(
            scan["frames"].as_u64(),
            info["frames"].as_u64(),
            "{name}: frame count"
        );
        for key in ["independent_frames", "dependent_frames"] {
            assert_eq!(scan[key].as_u64(), info[key].as_u64(), "{name}: {key}");
        }
        assert_eq!(scan["containers"].as_u64(), Some(0), "{name}: containers");
        assert_eq!(
            scan["containers"], verify["emdf"]["containers"],
            "{name}: containers against the verifier"
        );
        let found = verify["failures"]["sync_errors"]
            .as_u64()
            .expect("sync_errors");
        assert!(
            scan["sync_errors"].as_u64().expect("sync_errors") <= found,
            "{name}: emdf reports {} sync errors, verify {found}",
            scan["sync_errors"]
        );
    }
}

/// Rewrites the sampling-frequency code of every major sync at or after byte
/// `from` and repairs its CRC-16, the way `tools/thd_patch_major_sync.py`
/// rewrites a field; returns how many major syncs changed and where the last
/// whole access unit ends.
fn patch_rate_after(bytes: &mut [u8], from: u64, code: u8) -> (usize, usize) {
    let mut extractor = oadec_truehd::Extractor::new();
    extractor.push(bytes);
    let mut units = Vec::new();
    while let Some(unit) = extractor.next_unit().expect("the clip frames") {
        units.push((unit.offset, unit.bytes.len(), unit.has_major_sync));
    }
    let (rest, _) = extractor.finish().expect("the clip frames");
    units.extend(
        rest.iter()
            .map(|u| (u.offset, u.bytes.len(), u.has_major_sync)),
    );
    let mut changed = 0;
    for &(offset, _, has_major_sync) in &units {
        if !has_major_sync || offset < from {
            continue;
        }
        // the major sync follows the four-byte access-unit header
        let at = offset as usize + 4;
        let ms = oadec_truehd::MajorSync::parse(&bytes[at..]).expect("a major sync");
        assert!(ms.crc_ok, "the clip is intact at byte {offset}");
        assert_eq!(
            ms.format_info.sampling_frequency_code, 0,
            "the clip is 48 kHz"
        );
        bytes[at + 4] = (bytes[at + 4] & 0x0F) | (code << 4);
        let crc_at = at + ms.len_bytes - 2;
        let crc = oadec_bits::CRC16_MAJOR_SYNC.update_bytes(0, &bytes[at..crc_at]);
        bytes[crc_at..crc_at + 2].copy_from_slice(&crc.to_be_bytes());
        changed += 1;
    }
    let end = units
        .last()
        .map_or(0, |&(offset, len, _)| offset as usize + len);
    (changed, end)
}

/// The chunks of a RIFF or RF64 WAVE file up to `data`: (id, body offset,
/// declared size).
fn wave_chunks(bytes: &[u8]) -> Vec<([u8; 4], usize, u64)> {
    assert!(matches!(&bytes[..4], b"RIFF" | b"RF64"));
    assert_eq!(&bytes[8..12], b"WAVE");
    let mut out = Vec::new();
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        out.push((id, at + 8, size as u64));
        if &id == b"data" {
            break;
        }
        at += 8 + size + (size & 1);
    }
    out
}

/// A configuration change at a major sync ends the output where it happens,
/// in a file that says so, and the run exits 7.
///
/// It used to stop the decode with exit 2 before the WAVE header was patched,
/// leaving `data` at zero bytes over every sample written before the change.
/// `verify` counts the change and exits 7, and a delivery decides between 0
/// and 7 with the faults `verify` uses.
///
/// No stored clip changes configuration (`concat-title-137-title-157.thd` splices two
/// streams with the same one), so the stream is made the way the remediation
/// report made it: every major sync of the title-137 head from byte 1 101 614 on
/// says 44,1 kHz instead of 48, its CRC repaired, and the cut ends at the last
/// whole access unit so that the change is the only thing wrong with it.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_configuration_change_leaves_a_consistent_wav_and_exits_7() {
    let clip = media_dir().join("clips").join("title-137-head50m.thd");
    require(&clip);
    let dir = std::env::temp_dir().join(format!("oadec-config-change-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = std::fs::read(&clip).unwrap();
    let (changed, end) = patch_rate_after(&mut bytes, 1_101_614, 8);
    assert!(changed > 0, "no major sync after the splice point");
    bytes.truncate(end);
    let spliced = dir.join("rate-change.thd");
    std::fs::write(&spliced, &bytes).unwrap();

    let report = verify_json(&spliced);
    assert!(
        report["failures"]["config_changes"].as_u64().unwrap() >= 1,
        "verify does not see the change: {:?}",
        nonzero_failures(&report)
    );
    eprintln!("verify: {:?}", nonzero_failures(&report));

    let wav = dir.join("out.wav");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-p", "2", "--format", "wav", "-o"])
        .arg(&wav)
        .arg(&spliced)
        .output()
        .expect("run oadec decode");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert!(
        err.contains("the sampling frequency changed at a major sync"),
        "{err}"
    );
    assert!(err.contains("stopped at access unit"), "{err}");

    let b = std::fs::read(&wav).unwrap();
    assert_eq!(&b[..4], b"RIFF", "a short file keeps the RIFF form");
    assert_eq!(
        u64::from(u32::from_le_bytes(b[4..8].try_into().unwrap())),
        b.len() as u64 - 8,
        "the RIFF size covers the file"
    );
    let chunks = wave_chunks(&b);
    let &(_, fmt, _) = chunks.iter().find(|c| &c.0 == b"fmt ").expect("fmt");
    let block_align = u64::from(u16::from_le_bytes(
        b[fmt + 12..fmt + 14].try_into().unwrap(),
    ));
    let &(_, data, size) = chunks.iter().find(|c| &c.0 == b"data").expect("data");
    assert!(size > 0, "the samples before the change are declared");
    assert_eq!(size % block_align, 0, "whole frames");
    assert_eq!(
        data as u64 + size + (size & 1),
        b.len() as u64,
        "the data chunk is the rest of the file"
    );

    // the object path stops at the same access unit and finishes its files
    let base = dir.join("objects");
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "--format", "damf", "-o"])
        .arg(&base)
        .arg(&spliced)
        .output()
        .expect("run oadec decode");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert!(
        err.contains("the sampling frequency changed at a major sync"),
        "{err}"
    );
    let caf = std::fs::read(dir.join("objects.atmos.audio")).unwrap();
    assert_eq!(&caf[52..56], b"data");
    assert_eq!(
        i64::from_be_bytes(caf[56..64].try_into().unwrap()),
        caf.len() as i64 - 64,
        "the CAF data size covers the rest of the file"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The first byte at or after `from` that lies inside a substream segment, the
/// substream it belongs to, and where the last whole access unit ends.
fn first_segment_byte_at_or_after(bytes: &[u8], from: u64) -> (u64, usize, usize) {
    let mut extractor = oadec_truehd::Extractor::new();
    extractor.push(bytes);
    let mut units = Vec::new();
    while let Some(unit) = extractor.next_unit().expect("the clip frames") {
        units.push(unit);
    }
    let (rest, _) = extractor.finish().expect("the clip frames");
    units.extend(rest);
    let end = units
        .last()
        .map_or(0, |u| u.offset as usize + u.bytes.len());
    let mut config = None;
    for unit in &units {
        let (au, cfg) =
            oadec_truehd::AccessUnit::parse(&unit.bytes, config.as_ref()).expect("the clip parses");
        config = Some(cfg);
        for i in 0..au.directory.len() {
            let r = au.segment_range(i);
            let (start, stop) = (unit.offset + r.start as u64, unit.offset + r.end as u64);
            let at = from.max(start);
            if at < stop {
                return (at, i, end);
            }
        }
    }
    panic!("no segment byte at or after {from}");
}

/// `verify --decode` reports a corrupted audio byte through the decode of every
/// presentation that reads it, and not only through the segment checks the
/// scan makes.
///
/// One byte of a substream segment of the title-137 head, the first at or after byte
/// 6 000 000, is inverted; the head is cut at its last whole access unit so
/// that the byte is the only thing wrong with it, and the same cut without the
/// change is checked first. Measured, that byte breaks its segment's parity and
/// CRC, and the decoders of the presentations that read its substream stop at
/// that access unit before the next check word is due, so the statistic shows
/// a stopped decode there; a presentation that does not read the substream
/// evaluates its words to the end. Only a corruption that keeps the segment
/// checks intact and the samples in range is left for the check word alone.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn verify_decode_reports_a_corrupted_segment_in_every_presentation_that_reads_it() {
    let clip = media_dir().join("clips").join("title-137-head50m.thd");
    require(&clip);
    let mut bytes = std::fs::read(&clip).unwrap();
    let (at, substream, end) = first_segment_byte_at_or_after(&bytes, 6_000_000);
    bytes.truncate(end);
    let dir = std::env::temp_dir().join(format!("oadec-verify-decode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let intact = dir.join("head.thd");
    std::fs::write(&intact, &bytes).unwrap();
    bytes[at as usize] ^= 0xFF;
    let corrupt = dir.join("corrupt.thd");
    std::fs::write(&corrupt, &bytes).unwrap();

    let verify = |path: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["verify", "--decode", "--json"])
            .arg(path)
            .output()
            .expect("run oadec verify");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "verify --decode is not JSON ({e}): {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code(), report)
    };

    let (code, report) = verify(&intact);
    let checks = &report["lossless_checks"];
    assert_eq!(code, Some(0), "{:?} {checks}", nonzero_failures(&report));
    assert!(checks["evaluated"].as_u64().unwrap() > 0, "{checks}");
    assert_eq!(checks["failed"].as_u64(), Some(0), "{checks}");

    let (code, report) = verify(&corrupt);
    let checks = &report["lossless_checks"];
    eprintln!(
        "byte {at} (substream {substream}) inverted: failures {:?}; lossless checks {checks}",
        nonzero_failures(&report)
    );
    assert_eq!(code, Some(7));
    let per = checks["per_presentation"].as_array().unwrap();
    let saw_it = |p: &Value| !p["error"].is_null() || p["failed"].as_u64().unwrap() > 0;
    assert!(
        per.iter().any(saw_it),
        "no presentation's decode saw the byte: {checks}"
    );
    // presentation 0 is the two-channel substream 0 alone
    let first = per
        .iter()
        .find(|p| p["presentation"].as_u64() == Some(0))
        .expect("presentation 0");
    if substream > 0 {
        assert!(first["error"].is_null(), "{checks}");
        assert_eq!(first["failed"].as_u64(), Some(0), "{checks}");
        assert!(first["evaluated"].as_u64().unwrap() > 0, "{checks}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// title-214 is spliced twice, at access units 54205 and 77078, and `truehdd`
/// calls the stream conformant. Both branches must be seen and both must reach
/// every substream of their access unit, because the decoder skips the lossless
/// check word where the branch is: the branch that reached the one restart
/// header it was judged at left presentations 0 and 2 skipping the check at
/// 54205 where 1 and 3 failed it, and the splice at 77078, which moves neither
/// clock and only changes the peak data rate its major sync declares, was not
/// seen at all. Nothing may fail a check word in this title.
#[test]
#[ignore = "needs OADEC_MEDIA"]
fn a_branch_reaches_every_presentation() {
    let clip = media_dir().join("verify-2026-09-14/clips/title-214.thd");
    require(&clip);
    let out = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["verify", "--decode", "--json"])
        .arg(&clip)
        .output()
        .expect("run oadec verify");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "verify --decode is not JSON ({e}): {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let timing = &report["timing_stats"];
    assert_eq!(timing["valid_branches"].as_u64(), Some(2), "{timing}");
    assert_eq!(timing["invalid_branches"].as_u64(), Some(0), "{timing}");
    let units: Vec<u64> = timing["branches"]
        .as_array()
        .expect("the branches")
        .iter()
        .map(|b| b["unit"].as_u64().expect("an access unit"))
        .collect();
    assert_eq!(units, vec![54205, 77078], "{timing}");

    let checks = &report["lossless_checks"];
    let per = checks["per_presentation"]
        .as_array()
        .expect("a row per presentation");
    assert_eq!(per.len(), 4, "{checks}");
    for row in per {
        assert_eq!(
            row["skipped"].as_u64(),
            Some(2),
            "presentation {} did not hear about both branches: {row}",
            row["presentation"]
        );
        assert_eq!(
            row["failed"].as_u64(),
            Some(0),
            "presentation {} failed a check word: {row}",
            row["presentation"]
        );
    }
    assert_eq!(checks["failed"].as_u64(), Some(0), "{checks}");
    assert_eq!(report["clean"], true, "the title is clean");
    assert_eq!(out.status.code(), Some(0), "verify --decode: {report}");
}
