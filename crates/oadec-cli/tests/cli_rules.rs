//! The rule catalog as `verify` uses it: every counter it has always reported
//! is a rule whose findings add up to it, a listing limit changes no count,
//! the threshold moves the verdict and nothing else, and the report keeps its
//! verdict on the last line.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oadec_truehd::{AccessUnit, ExtraKind, Extractor, RuleId, Unit};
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

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-rules-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every access unit of a TrueHD file with its parsed framing.
fn units(bytes: &[u8]) -> Vec<(Unit, AccessUnit)> {
    let mut extractor = Extractor::new();
    extractor.push(bytes);
    let mut out = Vec::new();
    let mut config = None;
    let mut take = |unit: Unit, out: &mut Vec<(Unit, AccessUnit)>| {
        let (au, cfg) = AccessUnit::parse(&unit.bytes, config.as_ref()).unwrap();
        config = Some(cfg);
        out.push((unit, au));
    };
    while let Some(unit) = extractor.next_unit().unwrap() {
        take(unit, &mut out);
    }
    for unit in extractor.finish().unwrap().0 {
        take(unit, &mut out);
    }
    out
}

/// The fixture with one byte inverted in the middle of substream 1 of the unit
/// after each of `count` major syncs past the middle of the stream: one fault
/// per restart section, since a segment that fails to parse leaves its
/// substream unread until the next restart.
fn corrupt_segments(count: usize) -> Vec<u8> {
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let all = units(&bytes);
    let half = all.len() / 2;
    let picks: Vec<usize> = (half..all.len() - 1)
        .filter(|&i| all[i].0.has_major_sync && !all[i + 1].0.has_major_sync)
        .take(count)
        .map(|i| {
            let (u, au) = &all[i + 1];
            let r = au.segment_range(1);
            u.offset as usize + (r.start + r.end) / 2
        })
        .collect();
    assert_eq!(picks.len(), count);
    for at in picks {
        bytes[at] ^= 0xFF;
    }
    bytes
}

/// The fixture with the parity byte of one mid-stream Evolution block changed.
fn corrupt_evolution_parity() -> Vec<u8> {
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let all = units(&bytes);
    let at = all
        .iter()
        .skip(all.len() / 2)
        .find_map(|(u, au)| {
            let extra = au.extra.as_ref()?;
            matches!(extra.kind, ExtraKind::Evolution { .. }).then(|| {
                u.offset as usize + au.segments_end() + 2 + usize::from(extra.length_words) * 2 - 1
            })
        })
        .unwrap();
    bytes[at] ^= 0x5A;
    bytes
}

/// The fixture with the DVD-Audio pattern written where a major sync would sit
/// in a minor-sync unit past the middle: a resync over skipped bytes.
fn corrupt_with_a_foreign_pattern() -> Vec<u8> {
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let all = units(&bytes);
    let (u, _) = all
        .iter()
        .skip(all.len() / 2)
        .find(|(u, _)| !u.has_major_sync)
        .unwrap();
    let at = u.offset as usize + 4;
    bytes[at..at + 4].copy_from_slice(&[0xF8, 0x72, 0x6F, 0xBB]);
    bytes
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_string()
}

fn verify_json(path: &str, extra: &[&str]) -> (Option<i32>, Value) {
    let mut args = vec!["verify", "--json"];
    args.extend_from_slice(extra);
    args.push(path);
    let out = oadec(&args);
    let report = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{path}: {e}: {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code(), report)
}

#[test]
fn a_truehd_cut_warns_at_a_restart_and_fails_after_advance_underflow() {
    use oadec_synth::recipe::Made;
    use oadec_synth::signal::noise;
    use oadec_synth::{Coding, Family, Layout, UnitPlan};

    let dir = temp("truehd-cut");
    for rate in [48_000, 96_000] {
        let spa = rate as usize / 1200;
        let made = Made {
            layout: Layout::new(Family::TrueHd, rate, 2),
            plans: vec![UnitPlan::uniform(&[spa], &[Coding::default(), Coding::default()]); 24],
            pcm: vec![noise(24 * spa, 16, 1), noise(24 * spa, 16, 2)],
        };
        let stream = made.stream().unwrap();
        let original = write(&dir, "original.thd", &stream.bytes);
        let pcm = decode_frames(&dir, &original, 0, "original").unwrap();
        assert_eq!(pcm.len(), 24 * spa * 2);

        for (from, to, invalid) in [(3, 5, true), (6, 8, false)] {
            let bytes = [
                &stream.bytes[..stream.unit_offsets[from]],
                &stream.bytes[stream.unit_offsets[to]..],
            ]
            .concat();
            let path = write(&dir, "cut.thd", &bytes);
            let expected_code = Some(if invalid { 7 } else { 0 });
            let (code, json) = verify_json(&path, &["--decode"]);
            assert_eq!(code, expected_code, "{json}");
            assert_eq!(verify_json(&path, &["--fail-on", "warning"]).0, Some(7));
            assert_eq!(json["lossless_checks"]["skipped"], 1, "{json}");
            let rules = json["diagnostics"]["rules"].as_array().unwrap();
            let find = |id| rules.iter().find(|r| r["id"].as_str() == Some(id));
            let issue = find(if invalid {
                "timing.invalid_branch"
            } else {
                "timing.same_rate_jump"
            })
            .unwrap();
            assert_eq!(issue["count"], 1, "{issue}");
            assert_eq!(find("timing.same_rate_jump").is_some(), !invalid);
            let text = oadec(&["verify", "--decode", &path]);
            let text = String::from_utf8_lossy(&text.stdout);
            assert!(text.contains("1 skipped at branches"), "{text}");
            if invalid {
                let branch = &json["timing_stats"]["branches"][0];
                for key in ["advance_step", "fifo_duration", "within_75ms", "data_rate"] {
                    assert_eq!(branch[key], true, "{branch}");
                }
                assert_eq!(branch["first_suspect_unit"], from);
                assert_eq!(branch["shortfall_samples"], spa);
                assert!(text.contains("First delivery shortfall"), "{text}");
                assert!(!text.contains("failed: none"), "{text}");
            } else {
                assert_eq!(issue["severity"], "warning", "{issue}");
                assert_eq!(issue["magnitude"], spa * (to - from), "{issue}");
                assert!(text.contains("missing units could explain"), "{text}");
            }

            let output = dir.join("cut.pcm");
            let decode = oadec(&[
                "decode",
                &path,
                "-p",
                "0",
                "--format",
                "pcm",
                "--order",
                "stream",
                "-o",
                output.to_str().unwrap(),
            ]);
            let warnings = String::from_utf8_lossy(&decode.stderr);
            assert_eq!(decode.status.code(), expected_code, "{warnings}");
            assert_eq!(
                warnings
                    .lines()
                    .filter(|l| l.contains("warning: 1 timing.same_rate_jump finding"))
                    .count(),
                usize::from(!invalid),
                "{warnings}"
            );
            let expected: Vec<u8> = pcm[..from * spa * 2]
                .iter()
                .chain(&pcm[to * spa * 2..])
                .flatten()
                .copied()
                .collect();
            assert!(
                std::fs::read(output).unwrap() == expected,
                "PCM at {rate} Hz, cut {from}..{to}"
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every counter `verify --json` has always reported is a rule, and the
/// findings of that rule add up to it -- on a clean stream and on five kinds of
/// damage. The verdict is the same whichever of the two is read.
#[test]
fn every_counter_verify_reports_has_its_findings() {
    let dir = temp("counters");
    let original = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let mut garbage_first = vec![0x11u8; 37];
    garbage_first.extend_from_slice(&original);
    let cut = original[..original.len() - 101].to_vec();
    let cases = [
        ("clean", original.clone()),
        ("segments", corrupt_segments(3)),
        ("evolution-parity", corrupt_evolution_parity()),
        ("foreign-pattern", corrupt_with_a_foreign_pattern()),
        ("leading-garbage", garbage_first),
        ("cut", cut),
    ];
    for (name, bytes) in cases {
        let path = write(&dir, &format!("{name}.mlp"), &bytes);
        let (code, report) = verify_json(&path, &[]);
        let failures = report["failures"].as_object().unwrap();
        let rules = report["diagnostics"]["rules"].as_array().unwrap();
        for (counter, value) in failures {
            let value = value.as_u64().unwrap();
            let rule = RuleId::from_legacy_counter(counter)
                .unwrap_or_else(|| panic!("{name}: counter {counter} has no rule"));
            let magnitude = rules
                .iter()
                .find(|r| r["id"] == rule.info().id)
                .map_or(0, |r| r["magnitude"].as_u64().unwrap());
            assert_eq!(
                magnitude,
                value,
                "{name}: {counter} is {value}, the findings of {} add up to {magnitude}",
                rule.info().id
            );
        }
        let counters_clean = failures.values().all(|v| v.as_u64() == Some(0));
        assert_eq!(report["clean"], counters_clean, "{name}");
        assert_eq!(code, Some(if counters_clean { 0 } else { 7 }), "{name}");
        if name != "clean" {
            assert!(!counters_clean, "{name}: the damage was not seen at all");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Every finding is counted whatever the limit; the limit decides only how
/// many are listed.
#[test]
fn a_listing_limit_never_changes_a_count() {
    let dir = temp("limit");
    let path = write(&dir, "segments.mlp", &corrupt_segments(5));
    let (code_all, all) = verify_json(&path, &["--max-per-rule", "0"]);
    let (code_one, one) = verify_json(&path, &["--max-per-rule", "1"]);
    assert_eq!(code_all, code_one);
    assert_eq!(all["failures"], one["failures"]);
    let rules_all = all["diagnostics"]["rules"].as_array().unwrap();
    let rules_one = one["diagnostics"]["rules"].as_array().unwrap();
    assert_eq!(rules_all.len(), rules_one.len());
    let mut limited = false;
    for (a, b) in rules_all.iter().zip(rules_one) {
        assert_eq!(a["id"], b["id"]);
        assert_eq!(a["count"], b["count"], "{}", a["id"]);
        assert_eq!(a["magnitude"], b["magnitude"], "{}", a["id"]);
        assert_eq!(b["listed"], 1, "{}", b["id"]);
        assert_eq!(
            b["suppressed"].as_u64().unwrap() + 1,
            b["count"].as_u64().unwrap()
        );
        assert_eq!(a["suppressed"], 0, "--max-per-rule 0 lists every finding");
        limited |= b["count"].as_u64().unwrap() > 1;
    }
    assert!(limited, "no rule fired twice, so the limit was not tested");
    std::fs::remove_dir_all(&dir).ok();
}

/// The threshold moves the verdict and nothing else.
#[test]
fn the_threshold_moves_the_verdict_and_only_the_verdict() {
    let dir = temp("threshold");
    let path = write(&dir, "evo.mlp", &corrupt_evolution_parity());
    let (default_code, default_report) = verify_json(&path, &[]);
    let (fatal_code, fatal_report) = verify_json(&path, &["--fail-on", "fatal"]);
    assert_eq!(default_report["diagnostics"]["worst"], "error");
    assert_eq!(default_code, Some(7));
    assert_eq!(fatal_code, Some(0), "nothing fatal fired");
    assert_eq!(fatal_report["clean"], true);
    assert_eq!(default_report["failures"], fatal_report["failures"]);
    assert_eq!(
        default_report["diagnostics"]["rules"],
        fatal_report["diagnostics"]["rules"]
    );

    let clean = fixture("authored-scene.mlp");
    let clean = clean.to_str().unwrap();
    for level in ["info", "warning", "error", "fatal"] {
        let (code, report) = verify_json(clean, &["--fail-on", level]);
        let worst = report["diagnostics"]["worst"].as_str();
        let expect_fail = matches!(
            (worst, level),
            (Some("info"), "info") | (Some("warning"), "info" | "warning")
        );
        assert_eq!(
            code,
            Some(if expect_fail { 7 } else { 0 }),
            "--fail-on {level} on the clean fixture, worst {worst:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A reader of the report's tail -- a delivery gate keeps the last lines --
/// still finds the verdict last and the speed before it.
#[test]
fn the_verdict_stays_the_last_line() {
    let dir = temp("tail");
    let damaged = write(&dir, "segments.mlp", &corrupt_segments(3));
    for path in [
        damaged.as_str(),
        fixture("authored-scene.mlp").to_str().unwrap(),
    ] {
        let out = oadec(&["verify", path]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        let n = lines.len();
        assert!(lines[n - 1].starts_with("Result:"), "{text}");
        assert!(lines[n - 2].starts_with("Speed:"), "{text}");
        if path == damaged {
            assert!(text.contains("\nRules:"), "{text}");
            assert!(text.contains("segment.parity"), "{text}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// `oadec rules` names every rule, explains one, and refuses a name it does not
/// know; its Markdown is the committed catalog.
#[test]
fn the_catalog_names_every_rule_and_refuses_an_unknown_one() {
    let out = oadec(&["rules"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // the TrueHD catalog, then the catalog of the AC-3 family
    let ac3 = oadec_eac3::RuleId::ALL;
    assert_eq!(text.lines().count(), RuleId::ALL.len() + ac3.len());
    for rule in RuleId::ALL {
        assert!(text.contains(rule.info().id), "{}", rule.info().id);
    }
    for (rule, line) in ac3.iter().zip(text.lines().skip(RuleId::ALL.len())) {
        assert!(line.starts_with(rule.info().id), "{line}");
    }
    let one = oadec(&["rules", "segment.crc"]);
    assert_eq!(one.status.code(), Some(0));
    let said = String::from_utf8_lossy(&one.stdout).into_owned();
    assert!(said.contains("Severity:  error") && !said.contains("Delivery:"));
    // a rule of the AC-3 family says whether it is a fault of a delivery
    for (id, delivery) in [
        ("frame.crc", "a fault of what a decode delivers"),
        ("frame.tail_overrun", "a decode keeps its verdict"),
    ] {
        let one = oadec(&["rules", id]);
        assert_eq!(one.status.code(), Some(0), "{id}");
        let said = String::from_utf8_lossy(&one.stdout).into_owned();
        assert!(said.contains("Severity:  error"), "{said}");
        assert!(
            said.lines()
                .any(|l| l.starts_with("Delivery:") && l.contains(delivery)),
            "{said}"
        );
    }
    let listed = oadec(&["rules", "--json"]);
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let formats: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["format"].as_str().unwrap())
        .collect();
    assert_eq!(
        formats.iter().filter(|f| **f == "truehd").count(),
        RuleId::ALL.len()
    );
    assert_eq!(formats.iter().filter(|f| **f == "ac3").count(), ac3.len());
    assert_eq!(oadec(&["rules", "no.such_rule"]).status.code(), Some(2));
    let md = oadec(&["rules", "--markdown"]);
    let committed = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs")
            .join("conformance-rules.md"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    assert_eq!(String::from_utf8_lossy(&md.stdout), committed);
}

/// The options that move a verdict by rule are the AC-3 family's as they are
/// a TrueHD stream's, and so is `--require-disc bd`, which judges the bounds
/// of a primary audio stream of a Blu-ray Disc. What is about the decoder
/// buffer, and the disc formats that are TrueHD's alone, are refused there,
/// rather than read as applied while changing nothing.
#[test]
fn the_buffer_and_disc_options_are_refused_on_eac3_and_the_rule_options_taken() {
    let ec3 = fixture("authored-scene.ec3");
    let ec3 = ec3.to_str().unwrap();
    assert_eq!(oadec(&["verify", ec3]).status.code(), Some(0));
    // the checks of the family are rules: the threshold and the listing
    // limit are theirs as they are a TrueHD stream's
    for flag in [
        ["--fail-on", "error"],
        ["--fail-on", "info"],
        ["--max-per-rule", "3"],
        // the bounds Blu-ray Disc puts on a primary audio stream of the
        // family, which this one is within
        ["--require-disc", "bd"],
    ] {
        let out = oadec(&["verify", flag[0], flag[1], ec3]);
        assert_eq!(out.status.code(), Some(0), "{flag:?}");
    }
    let fifo = std::env::temp_dir().join(format!("oadec-rules-fifo-{}.csv", std::process::id()));
    for (flag, words) in [
        (
            ["--require-disc", "bd,dvda"],
            "--require-disc takes bd alone for an AC-3 or E-AC-3 stream",
        ),
        (
            ["--require-disc", "hddvd"],
            "--require-disc takes bd alone for an AC-3 or E-AC-3 stream",
        ),
        (
            ["--trace-fifo", fifo.to_str().unwrap()],
            "--trace-fifo is about the decoder buffer of a TrueHD stream",
        ),
    ] {
        let out = oadec(&["verify", flag[0], flag[1], ec3]);
        assert_eq!(out.status.code(), Some(2), "{flag:?}");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(said.contains(words), "{said}");
    }
    assert!(!fifo.exists());
}

/// `--require-profile` holds a stream of the AC-3 family to a delivery and
/// fails the run (exit 7) with one finding of the profile's rule where it
/// does not fit; it says nothing unless asked, and a TrueHD stream refuses
/// it (exit 2).
#[test]
fn a_required_profile_is_part_of_the_verdict_of_an_eac3_stream() {
    let ec3 = fixture("authored-scene.ec3");
    let ec3 = ec3.to_str().unwrap();
    let plain = oadec(&["verify", "--json", ec3]);
    assert_eq!(plain.status.code(), Some(0));
    // whole access units, one programme of constant parameters at 48 kHz
    for profiles in ["atsc", "cmaf", "atsc,cmaf"] {
        let out = oadec(&["verify", "--require-profile", profiles, ec3]);
        assert_eq!(out.status.code(), Some(0), "{profiles}");
    }
    // 448 kbit/s, above the 256 of Blu-ray Disc's secondary audio
    let out = oadec(&[
        "verify",
        "--json",
        "--require-profile",
        "bd-secondary,cmaf",
        ec3,
    ]);
    assert_eq!(out.status.code(), Some(7));
    let report: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    let findings = report["diagnostics"]["findings"].as_array().unwrap();
    let said: Vec<(&str, &str)> = findings
        .iter()
        .map(|f| (f["rule"].as_str().unwrap(), f["message"].as_str().unwrap()))
        .collect();
    assert_eq!(
        said,
        [(
            "disc.bd_secondary",
            "BD secondary audio no: 448 kbit/s in frame 0, above the 256 kbit/s of Figure 3-5"
        )]
    );
    // the same read from the standard input
    let piped = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["verify", "--require-profile", "bd-secondary", "-"])
        .stdin(std::fs::File::open(ec3).unwrap())
        .output()
        .expect("run oadec");
    assert_eq!(piped.status.code(), Some(7));
    let mlp = fixture("authored-scene.mlp");
    let out = oadec(&["verify", "--require-profile", "cmaf", mlp.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        said.contains("a TrueHD stream has --require-disc"),
        "{said}"
    );
    let out = oadec(&["verify", "--require-profile", "dvd", ec3]);
    assert_eq!(out.status.code(), Some(2));
}

/// Every run says how the stream fits each disc format; `--require-disc`
/// makes a format's fit part of the verdict, as one finding that names it.
#[test]
fn a_required_disc_format_is_part_of_the_verdict() {
    let path = fixture("authored-scene.mlp");
    let path = path.to_str().unwrap();
    let verdicts = |v: &Value| -> Vec<(String, String)> {
        v["disc"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["disc"].as_str().unwrap().to_string(),
                    r["verdict"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let (code, v) = verify_json(path, &[]);
    assert_eq!(code, Some(0));
    let pairs = |a: [(&str, &str); 3]| {
        a.iter()
            .map(|(d, w)| ((*d).to_string(), (*w).to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        verdicts(&v),
        pairs([("bd", "yes"), ("hddvd", "yes"), ("dvda", "no")]),
        "a 48 kHz object stream within its delivery bounds"
    );
    assert!(
        v["disc"]["rows"][2]["reasons"][0]["source"]
            .as_str()
            .unwrap()
            .contains("section 1")
    );

    // required and fitting: the verdict stands
    let (code, v) = verify_json(path, &["--require-disc", "bd,hddvd"]);
    assert_eq!(code, Some(0));
    assert_eq!(v["disc"]["required"], serde_json::json!(["bd", "hddvd"]));

    // required and not fitting: exit 7, one finding under disc.required
    let (code, v) = verify_json(path, &["--require-disc", "dvda"]);
    assert_eq!(code, Some(7));
    let rule = v["diagnostics"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "disc.required")
        .expect("a disc.required finding");
    assert_eq!(rule["count"], 1);
    assert!(
        rule["first_message"]
            .as_str()
            .unwrap()
            .starts_with("DVD-A no: DVD-Audio carries the FBB syntax")
    );

    // the text report: the verdicts, each reason once, the verdict last
    let out = oadec(&["verify", "--require-disc", "dvda", path]);
    assert_eq!(out.status.code(), Some(7));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Disc:              BD yes, HD DVD yes, DVD-A no (required: DVD-A)\n"),
        "{text}"
    );
    assert!(
        text.contains("                   DVD-Audio carries the FBB syntax; this stream is FBA\n")
    );
    assert!(text.lines().last().unwrap().starts_with("Result:"));
    assert!(
        oadec(&["verify", "--require-disc", "cd", path])
            .status
            .code()
            == Some(2)
    );
}

/// Decodes `path` at presentation `p` in stream order and returns the samples
/// as frames of bytes, or `None` when the decode stopped (exit 2).
fn decode_frames(dir: &Path, path: &str, p: usize, tag: &str) -> Option<Vec<Vec<u8>>> {
    let out = dir.join(format!("{tag}-p{p}.pcm"));
    let run = oadec(&[
        "decode",
        path,
        "-p",
        &p.to_string(),
        "--format",
        "pcm",
        "--order",
        "stream",
        "-o",
        out.to_str().unwrap(),
    ]);
    if run.status.code() == Some(2) {
        return None;
    }
    let bytes = std::fs::read(&out).unwrap();
    Some(bytes.chunks(3).map(<[u8]>::to_vec).collect())
}

/// A damage region says where a decode of the stream differs from a decode of
/// the undamaged one, and which presentations it reaches -- measured by
/// decoding both, not read back from the rule that drew the region.
#[test]
fn a_damage_region_is_where_the_decode_differs() {
    let dir = temp("region");
    let clean_path = fixture("authored-scene.mlp");
    let clean_path = clean_path.to_str().unwrap();
    let original = std::fs::read(clean_path).unwrap();
    let all = units(&original);
    let half = all.len() / 2;
    let target = (half..all.len() - 1)
        .find(|&i| all[i].0.has_major_sync && !all[i + 1].0.has_major_sync)
        .unwrap()
        + 1;
    let (unit, au) = &all[target];
    let range = au.segment_range(1);
    let base = unit.offset as usize + (range.start + range.end) / 2;
    // a byte of sample data whose change every presentation can decode past;
    // the first that does is taken, deterministically
    let (path, report) = (0..32)
        .find_map(|k| {
            let mut bytes = original.clone();
            bytes[base + k] ^= 0x10;
            let path = write(&dir, "dmg.mlp", &bytes);
            let probe = oadec(&[
                "decode",
                &path,
                "-p",
                "3",
                "--format",
                "pcm",
                "-o",
                dir.join("probe.pcm").to_str().unwrap(),
            ]);
            (probe.status.code() == Some(7)).then(|| {
                let (_, report) = verify_json(&path, &[]);
                (path, report)
            })
        })
        .expect("a sample byte whose change decodes through");
    let regions = report["diagnostics"]["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "{regions:?}");
    let r = &regions[0];
    assert_eq!(r["kind"], "audio", "{r}");
    let first = r["first_unit"].as_u64().unwrap();
    let last = r["last_unit"].as_u64().unwrap();
    assert_eq!(r["entry_unit"].as_u64(), Some(last + 1), "{r}");
    let hit: Vec<u64> = r["presentations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    let samples_per_unit = 40;
    for p in 0..4usize {
        let a = decode_frames(&dir, clean_path, p, "clean").unwrap();
        let b = decode_frames(&dir, &path, p, "dmg").unwrap();
        assert_eq!(a.len(), b.len(), "presentation {p}");
        let channels = a.len() / (all.len() * samples_per_unit);
        let differing: Vec<u64> = (0..a.len())
            .filter(|&i| a[i] != b[i])
            .map(|i| (i / channels / samples_per_unit) as u64)
            .collect();
        if hit.contains(&(p as u64)) {
            assert!(
                !differing.is_empty(),
                "presentation {p} is in the region and decodes the same"
            );
            assert!(
                differing.iter().all(|&u| (first..=last).contains(&u)),
                "presentation {p} differs outside units {first}..={last}: {:?}..{:?}",
                differing.first(),
                differing.last()
            );
        } else {
            assert!(
                differing.is_empty(),
                "presentation {p} is outside the region and differs"
            );
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A fault in a segment that carries a restart header does not end its own
/// damage: the substream is clean again only at its next restart header.
#[test]
fn a_fault_in_a_restart_segment_lasts_until_the_next_restart() {
    let dir = temp("restart-fault");
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let all = units(&bytes);
    let half = all.len() / 2;
    let majors: Vec<usize> = (half..all.len())
        .filter(|&i| all[i].0.has_major_sync)
        .take(2)
        .collect();
    let (m, next) = (majors[0], majors[1]);
    let (unit, au) = &all[m];
    assert!(
        au.directory[1].crc_present,
        "the fixture protects substream 1"
    );
    let range = au.segment_range(1);
    // the CRC byte closes the segment: the data and its parse are untouched
    bytes[unit.offset as usize + range.end - 1] ^= 0xFF;
    let path = write(&dir, "restart-crc.mlp", &bytes);
    let (_, report) = verify_json(&path, &[]);
    let regions = report["diagnostics"]["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "{regions:?}");
    let r = &regions[0];
    assert_eq!(r["first_unit"].as_u64(), Some(m as u64), "{r}");
    assert_eq!(r["last_unit"].as_u64(), Some(next as u64 - 1), "{r}");
    assert_eq!(r["entry_unit"].as_u64(), Some(next as u64), "{r}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Where an Evolution extra-data block of a unit sits: the block's first byte,
/// its body length in bytes, the frame length and the padding after the frame.
struct EvoBlock {
    block: usize,
    body_len: usize,
    frame_len: usize,
    padding: usize,
    reserved: u8,
}

fn evolution_blocks(bytes: &[u8]) -> Vec<EvoBlock> {
    units(bytes)
        .iter()
        .filter_map(|(u, au)| {
            let extra = au.extra.as_ref()?;
            let ExtraKind::Evolution { frame, reserved } = &extra.kind else {
                return None;
            };
            let body_len = usize::from(extra.length_words) * 2;
            Some(EvoBlock {
                block: u.offset as usize + au.segments_end(),
                body_len,
                frame_len: frame.len(),
                padding: body_len - 2 - frame.len() - 1,
                reserved: *reserved,
            })
        })
        .collect()
}

/// Writes the parity byte of the Evolution body that starts at `body` and is
/// `len` bytes long, as `extra.rs` checks it.
fn fix_evolution_parity(bytes: &mut [u8], body: usize, len: usize, reserved: u8) {
    let xor = bytes[body..body + len - 1].iter().fold(0u8, |a, b| a ^ b);
    bytes[body + len - 1] = xor ^ 0xA9 ^ (reserved << 4) ^ reserved;
}

/// A new rule that fails a stream fails it for every command that delivers
/// from it, not for `verify` alone.
fn assert_fails_verify_and_decode(dir: &Path, path: &str, rule: &str) {
    let (code, report) = verify_json(path, &[]);
    let fired: Vec<&str> = report["diagnostics"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(fired.contains(&rule), "{rule} did not fire: {fired:?}");
    assert_eq!(code, Some(7), "verify: {fired:?}");
    let pcm = dir.join("out.pcm");
    let decode = oadec(&[
        "decode",
        path,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        pcm.to_str().unwrap(),
    ]);
    assert_eq!(
        decode.status.code(),
        Some(7),
        "decode passes a stream verify fails for {rule}: {}",
        String::from_utf8_lossy(&decode.stderr)
    );
}

/// An Evolution frame whose declared length is longer than its container's
/// syntax: the length and the parity are rewritten consistently, so only the
/// new rule can see it.
#[test]
fn an_evolution_frame_longer_than_its_container_fails_the_stream() {
    let dir = temp("evo-length");
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let blocks = evolution_blocks(&bytes);
    let b = blocks
        .iter()
        .find(|b| b.padding >= 1 && b.frame_len > 0)
        .expect("an Evolution block with padding after its frame");
    let body = b.block + 2;
    let header = (u16::from(b.reserved) << 12) | (b.frame_len as u16 + 1);
    bytes[body..body + 2].copy_from_slice(&header.to_be_bytes());
    fix_evolution_parity(&mut bytes, body, b.body_len, b.reserved);
    let path = write(&dir, "evo-length.mlp", &bytes);
    assert_fails_verify_and_decode(&dir, &path, "evo.length_mismatch");
    let (_, report) = verify_json(&path, &[]);
    let failures = report["failures"].as_object().unwrap();
    assert!(
        failures.values().all(|v| v == 0),
        "only the new rule sees it: {failures:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Bytes inside an access unit after its extra-data block, which nothing
/// accounts for: two bytes inserted at the end of a minor-sync unit that
/// carries an Evolution block, its length and its check nibble rewritten so
/// the unit still frames.
#[test]
fn bytes_after_the_extra_data_fail_the_stream() {
    let dir = temp("extra-trailing");
    let original = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let all = units(&original);
    let (unit, au) = all
        .iter()
        .find(|(u, au)| {
            !u.has_major_sync
                && au
                    .extra
                    .as_ref()
                    .is_some_and(|x| matches!(x.kind, ExtraKind::Evolution { .. }))
        })
        .expect("a minor-sync unit with an Evolution block");
    let start = unit.offset as usize;
    let end = start + unit.bytes.len();
    let mut bytes = original[..end].to_vec();
    bytes.extend_from_slice(&[0, 0]);
    bytes.extend_from_slice(&original[end..]);
    let words = (unit.bytes.len() / 2 + 1) as u16;
    bytes[start] = (words >> 8) as u8 & 0x0F;
    bytes[start + 1] = (words & 0xFF) as u8;
    let dir_bytes = &bytes[start + 4..start + au.segments_start];
    let parity = bytes[start..start + 4]
        .iter()
        .chain(dir_bytes)
        .fold(0u8, |a, b| a ^ b);
    let folded = (parity >> 4) ^ (parity & 0x0F);
    bytes[start] |= (0x0F ^ folded) << 4;
    let path = write(&dir, "extra-trailing.mlp", &bytes);
    assert_fails_verify_and_decode(&dir, &path, "extra.trailing_bytes");
    std::fs::remove_dir_all(&dir).ok();
}

/// A minor-sync unit whose directory begins with 0xF872 is reported: an
/// encoder must avoid it (Dolby, section 4.5).
#[test]
fn a_minor_sync_that_emulates_a_major_one_is_reported() {
    let dir = temp("emulation");
    let path = write(&dir, "foreign.mlp", &corrupt_with_a_foreign_pattern());
    let (_, report) = verify_json(&path, &["--max-per-rule", "0"]);
    let rules = report["diagnostics"]["rules"].as_array().unwrap();
    // the unit fails its parity and is passed over, so the rule is seen at the
    // bytes skipped; spelled with a valid parity it is seen at the unit itself
    // (crates/oadec-truehd/src/extract.rs tests)
    assert!(
        rules.iter().any(|r| r["id"] == "sync.foreign_pattern"),
        "{rules:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// What the containers declare about their protection is reported, for the
/// TrueHD Evolution frames and for the E-AC-3 EMDF containers alike.
#[test]
fn the_protection_the_containers_declare_is_reported() {
    let (_, report) = verify_json(fixture("authored-scene.mlp").to_str().unwrap(), &[]);
    let p = &report["extra"]["protection"];
    assert_eq!(p["containers"], 63, "{p}");
    assert_eq!(p["key_ids"]["0"], 63, "{p}");
    assert_eq!(p["primary_bytes"]["1"], 63, "{p}");
    assert_eq!(p["secondary_bytes"]["0"], 63, "{p}");
    assert_eq!(p["reserved_primary_code"], 0, "{p}");
    let out = oadec(&[
        "emdf",
        "--json",
        fixture("authored-scene.ec3").to_str().unwrap(),
    ]);
    let emdf: Value = serde_json::from_slice(&out.stdout).unwrap();
    let p = &emdf["protection"];
    assert_eq!(p["primary_bytes"]["4"], p["containers"], "{p}");
    assert_eq!(p["secondary_bytes"]["1"], p["containers"], "{p}");
}

/// A primary protection length coded 00, which ETSI TS 102 366 reserves, is
/// reported.
#[test]
fn a_reserved_protection_length_is_reported() {
    let dir = temp("protection");
    let mut bytes = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let b = evolution_blocks(&bytes)
        .into_iter()
        .find(|b| b.frame_len > 0)
        .expect("an Evolution frame");
    let frame_start = b.block + 4;
    let frame = bytes[frame_start..frame_start + b.frame_len].to_vec();
    let c = oadec_emdf::container::parse_evolution(&frame).unwrap();
    assert_eq!(
        c.protection.primary_code, 1,
        "the fixture codes an 8-bit word"
    );
    // the primary length code is the two bits four before the words
    for k in 0..2 {
        let bit = c.protection.bits_offset - 4 + k;
        bytes[frame_start + bit / 8] &= !(0x80 >> (bit % 8));
    }
    fix_evolution_parity(&mut bytes, b.block + 2, b.body_len, b.reserved);
    let path = write(&dir, "reserved-code.mlp", &bytes);
    let (_, report) = verify_json(&path, &[]);
    let fired: Vec<&str> = report["diagnostics"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(fired.contains(&"evo.protection_reserved"), "{fired:?}");
    assert_eq!(report["extra"]["protection"]["reserved_primary_code"], 1);
    std::fs::remove_dir_all(&dir).ok();
}

/// After a change of the configuration the buffer is that of the new stream:
/// its rate, and the substreams each of its decoders reads.
#[test]
fn the_decoder_buffer_follows_a_change_of_the_stream() {
    let dir = temp("buffer-change");
    let buffer = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let out = oadec(&["verify", "--json", path.to_str().unwrap()]);
        let mut report: Value = serde_json::from_slice(&out.stdout).unwrap();
        (report["units"].as_u64().unwrap(), report["buffer"].take())
    };
    let [a, b] =
        ["truehd-20-44k.thd", "truehd-51-88k.thd"].map(|f| std::fs::read(fixture(f)).unwrap());
    let (before, _) = buffer("a.thd", &a);
    let (_, alone) = buffer("b.thd", &b);
    let (_, both) = buffer("both.thd", &[a, b].concat());
    assert_eq!(
        (&alone["restarts"], &both["restarts"]),
        (&0.into(), &1.into())
    );
    // the second stream fills the buffer more than the first, at every place
    let peaks = |buffer: &Value, later: u64| -> Vec<_> {
        let of = |d: &Value| {
            let unit = d["unit"].as_u64().unwrap() + later;
            (d["substream_mask"].clone(), d["depth"].clone(), unit)
        };
        let lists = [&buffer["decoders"], &buffer["substreams"]];
        let each = lists.into_iter().flat_map(|l| l.as_array().unwrap());
        each.chain([&buffer["whole_stream"]]).map(of).collect()
    };
    assert_eq!(peaks(&both, 0), peaks(&alone, before));
    assert_eq!(both["max_data_rate"]["bps"], alone["max_data_rate"]["bps"]);
    std::fs::remove_dir_all(&dir).ok();
}

/// The decoder-buffer peaks are reported and hang together, and the trace
/// has a row for every access unit.
#[test]
fn the_decoder_buffer_is_reported_and_traced() {
    let dir = temp("buffer");
    let trace = dir.join("trace.csv");
    let clip = fixture("authored-scene.mlp");
    let out = oadec(&[
        "verify",
        "--json",
        "--trace-fifo",
        trace.to_str().unwrap(),
        clip.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let b = &report["buffer"];
    let units = report["units"].as_u64().unwrap();
    let whole = b["whole_stream"]["depth"].as_u64().unwrap();
    assert!(whole > 0 && whole <= 120_000, "{b}");
    for d in b["decoders"].as_array().unwrap() {
        assert!(d["depth"].as_u64().unwrap() <= whole, "{b}");
    }
    for s in b["substreams"].as_array().unwrap() {
        assert!(
            s["depth"].as_u64().unwrap() <= s["allowed"].as_u64().unwrap(),
            "{b}"
        );
    }
    let latency = b["max_latency"]["samples"].as_u64().unwrap();
    assert!((40..=3600).contains(&latency), "{b}");
    assert!(b["max_data_rate"]["unit"].as_u64().unwrap() < units);
    let rows = std::fs::read_to_string(&trace).unwrap().lines().count() as u64;
    assert_eq!(rows, units + 1, "a header and one row a unit");
    std::fs::remove_dir_all(&dir).ok();
}
