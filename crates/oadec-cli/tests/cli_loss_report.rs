//! The loss report of the object outputs, held to its schema and to what it
//! says today.
//!
//! `--loss-report` writes the ledger of what a DAMF set or an ADM BWF file
//! does not carry of its programme, and stderr prints the same ledger a class
//! to a line. Both may change on purpose (a new kind, a new count); nothing
//! else of an object output may. So the report has a schema,
//! `docs/schemas/loss-report.schema.json`, and every report these tests make
//! is checked against it by the small validator below (no dependency is added
//! for it: it reads the keywords the schema uses and refuses any other). What
//! each fixture's report and loss lines say is recorded under
//! `tests/loss-golden/`, one file per stream; after a change that is meant to
//! move them:
//!
//! ```text
//! OADEC_BLESS=1 cargo test -p oadec-cli --test cli_loss_report
//! ```
//!
//! and read the difference before committing it. A recording run fails on
//! purpose, each test naming the file it recorded and whether it changed; a CI
//! run (`CI` set) refuses to record.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use oadec_spatial::{LossClass, LossKind};
use serde_json::{Value, json};

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn schema() -> Value {
    let path = manifest_dir().join("../../docs/schemas/loss-report.schema.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
    serde_json::from_str(&text).expect("the schema is JSON")
}

// ---------------------------------------------------------------------------
#[path = "support/schema.rs"]
mod schema_check;
use schema_check::validate;

fn violations(report: &Value) -> Vec<String> {
    let root = schema();
    let mut errors = Vec::new();
    validate(&root, &root, report, "$", &mut errors);
    // the one rule the keywords above do not say: a kind has one class
    for loss in report["losses"].as_array().into_iter().flatten() {
        let (Some(kind), Some(class)) = (loss["kind"].as_str(), loss["class"].as_str()) else {
            continue;
        };
        if let Some(want) = root["x-oadec-kind-class"][kind].as_str()
            && want != class
        {
            errors.push(format!(
                "$.losses: {kind} is reported as {class}, not {want}"
            ));
        }
    }
    errors
}

fn assert_valid(report: &Value, what: &str) {
    let errors = violations(report);
    assert!(
        errors.is_empty(),
        "{what} breaks the schema:\n{}",
        errors.join("\n")
    );
}

// ---------------------------------------------------------------------------
// The schema against the code and against reports it must refuse.

/// The kinds and classes of the schema are the ones the ledger has, in
/// reporting order, each kind with its class.
#[test]
fn the_schema_names_the_kinds_and_classes_of_the_ledger() {
    let root = schema();
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let kinds: Vec<String> = LossKind::ALL.iter().map(|k| k.name().to_string()).collect();
    assert_eq!(names(&root["$defs"]["kind"]["enum"]), kinds);
    let classes: Vec<String> = LossClass::ALL
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    assert_eq!(names(&root["$defs"]["class"]["enum"]), classes);
    let map = root["x-oadec-kind-class"].as_object().unwrap();
    assert_eq!(map.len(), LossKind::ALL.len());
    for kind in LossKind::ALL {
        assert_eq!(
            map[kind.name()].as_str(),
            Some(kind.class().name()),
            "{}",
            kind.name()
        );
    }
    assert_eq!(
        root["properties"]["schema"]["enum"],
        json!([oadec_spatial::loss::REPORT_SCHEMA]),
        "the report names the version of the schema it follows"
    );
    // the kinds whose class sets exit code 4, as docs/exit-codes.md has them
    let declared: Vec<&str> = LossKind::ALL
        .iter()
        .filter(|k| k.class() == LossClass::DeclaredLoss)
        .map(|k| k.name())
        .collect();
    assert_eq!(
        declared,
        [
            "isf-dropped",
            "out-of-order-written-as-is",
            "non-profile-sample-rate"
        ]
    );
}

/// A report that is wrong in each way the schema can say is refused, and the
/// right one is not: a validator that accepts everything would pass every
/// golden below.
#[test]
fn the_validator_refuses_what_the_schema_refuses() {
    let good = json!({
        "schema": 2,
        "target": "adm",
        "declared_loss": true,
        "losses": [
            {"kind": "ramp-replaced", "class": "profile-reduction", "count": 4,
             "examples": [{"element": 11, "sample": 0}, {"element": 11, "sample": 1536},
                          {"element": 12, "sample": 0}]},
            {"kind": "isf-dropped", "class": "declared-loss", "count": 10,
             "examples": [{"element": 0, "sample": 0}]}
        ],
        "ramp_sources": {"1536": 3, "32": 1},
        "overrides": [
            {"flag": "joc-lag", "value": 3, "default": 2},
            {"flag": "joc-low-band", "value": "plain", "default": "filtered"}
        ]
    });
    assert_valid(&good, "the good report");

    type Change<'a> = &'a dyn Fn(&mut Value);
    let broken = |change: Change| -> Vec<String> {
        let mut v = good.clone();
        change(&mut v);
        violations(&v)
    };
    let cases: [(&str, Change); 15] = [
        ("no schema", &|v| {
            v.as_object_mut().unwrap().remove("schema");
        }),
        ("schema 1", &|v| v["schema"] = json!(1)),
        ("no target", &|v| {
            v.as_object_mut().unwrap().remove("target");
        }),
        ("another target", &|v| v["target"] = json!("wav")),
        ("a field more", &|v| v["comment"] = json!("x")),
        ("declared_loss as text", &|v| {
            v["declared_loss"] = json!("no")
        }),
        ("an unknown kind", &|v| {
            v["losses"][0]["kind"] = json!("gain-dropped")
        }),
        ("an unknown class", &|v| {
            v["losses"][0]["class"] = json!("loss")
        }),
        ("a kind in another class", &|v| {
            v["losses"][1]["class"] = json!("approximation");
        }),
        ("a count of zero", &|v| v["losses"][0]["count"] = json!(0)),
        ("four examples", &|v| {
            v["losses"][0]["examples"]
                .as_array_mut()
                .unwrap()
                .push(json!({"element": 1, "sample": 1}));
        }),
        ("a negative sample", &|v| {
            v["losses"][0]["examples"][0]["sample"] = json!(-1);
        }),
        ("a ramp that is not a number", &|v| {
            v["ramp_sources"]["long"] = json!(1)
        }),
        ("an unknown override", &|v| {
            v["overrides"][0]["flag"] = json!("joc-gain")
        }),
        ("an override without a default", &|v| {
            v["overrides"][1].as_object_mut().unwrap().remove("default");
        }),
    ];
    for (what, change) in cases {
        assert!(!broken(change).is_empty(), "the validator accepted {what}");
    }
}

/// The report of a decode under each policy that writes one keeps the schema.
#[test]
fn the_policies_of_joc_compat_keep_the_schema() {
    let out = temp("policies");
    let report = out.join("loss.json");
    for policy in ["dolby", "dolby-unmuted"] {
        let output = Command::new(env!("CARGO_BIN_EXE_oadec"))
            .args(["decode", "tests/fixtures/authored-scene.ec3"])
            .args(["--format", "damf", "--joc-compat", policy])
            .arg("--loss-report")
            .arg(&report)
            .arg("-o")
            .arg(out.join("x"))
            .current_dir(manifest_dir())
            .output()
            .expect("run oadec");
        assert_eq!(output.status.code(), Some(0), "{policy}");
        let report = std::fs::read(&report).expect("the report");
        let report: Value = serde_json::from_slice(&report).expect("JSON");
        assert_eq!(report["policy"]["joc_compat"], policy);
        assert_valid(&report, policy);
    }
}

// ---------------------------------------------------------------------------
// What the fixtures' reports say today.

fn golden_dir() -> PathBuf {
    manifest_dir().join("tests").join("loss-golden")
}

/// Whether this run records the goldens instead of checking them. A recording
/// run is never a pass: every test that recorded fails and says so, so an
/// `OADEC_BLESS` left in an environment cannot turn the checks green in
/// silence; and a CI run refuses to record at all.
fn blessing() -> bool {
    let bless = std::env::var_os("OADEC_BLESS").is_some_and(|v| v == "1");
    assert!(
        !(bless && std::env::var_os("CI").is_some()),
        "OADEC_BLESS=1 in CI: goldens are recorded by hand and read before they are committed, never by CI"
    );
    bless
}

/// The streams whose object outputs are recorded: every stream of the two
/// fixture directories, the ones that are no object programme too (what they
/// say is a refusal, and that is part of the contract), and, as relative paths
/// from this crate, so that a recorded line is the same on every machine.
const STREAMS: [&str; 23] = [
    "tests/fixtures/authored-scene.ec3",
    "tests/fixtures/authored-scene.mlp",
    "tests/fixtures/mlp-41-48k.mlp",
    "tests/fixtures/mlp-51-96k.mlp",
    "tests/fixtures/mlp-quad-48k.mlp",
    "tests/fixtures/mlp-stereo-44k.mlp",
    "tests/fixtures/truehd-20-176k.thd",
    "tests/fixtures/truehd-20-192k.thd",
    "tests/fixtures/truehd-20-44k.thd",
    "tests/fixtures/truehd-51-88k.thd",
    "../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3",
    "../oadec-eac3/tests/fixtures/eac3-20-32000.ec3",
    "../oadec-eac3/tests/fixtures/eac3-20-44100.ec3",
    "../oadec-eac3/tests/fixtures/eac3-20-48000.ec3",
    "../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3",
    "../oadec-eac3/tests/fixtures/eac3-30.ec3",
    "../oadec-eac3/tests/fixtures/eac3-31.ec3",
    "../oadec-eac3/tests/fixtures/eac3-50.ec3",
    "../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3",
    "../oadec-eac3/tests/fixtures/eac3-71-coupled.ec3",
    "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3",
    "../oadec-eac3/tests/fixtures/joc-512-tones.ec3",
    // written by the test below, not committed: an ISF programme
    "isf-sr7.3.0.0.thd",
];

/// Options a stream is run with besides the defaults, one run each; every
/// stream also runs with none.
fn variants(stream: &str) -> Vec<Vec<&'static str>> {
    let name = stream.rsplit('/').next().unwrap();
    match name {
        // the source ramps: no ramp is replaced, and the file says it is outside the profile
        "authored-scene.mlp" => vec![vec!["--adm-interpolation", "real"]],
        // a measurement override is recorded; the warp mode the stream declares is kept
        "authored-scene.ec3" => vec![vec!["--joc-lag", "3"], vec!["--warp-mode", "stream"]],
        // the ISF objects: refused by default, dropped and declared on request
        "isf-sr7.3.0.0.thd" => vec![vec!["--isf", "drop"]],
        _ => Vec::new(),
    }
}

/// Options that only one of the outputs takes.
fn applies(format: &str, options: &[&str]) -> bool {
    !(format == "damf" && options.first() == Some(&"--adm-interpolation"))
}

fn golden_name(stream: &str) -> String {
    format!(
        "{}.txt",
        stream.rsplit('/').next().unwrap().replace('.', "-")
    )
}

/// The lines of stderr that are the loss summary (`damf: …`, `adm: …`) or a
/// refusal (`error: …`).
fn ledger_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|l| l.starts_with("damf: ") || l.starts_with("adm: ") || l.starts_with("error: "))
        .collect()
}

/// Runs each output of `stream` with each set of options and records the exit
/// code, the loss lines and the report, checking each report against the
/// schema on the way.
fn record(stream: &str, path: &Path, out: &Path) -> String {
    let mut t = String::new();
    let mut runs = vec![Vec::new()];
    runs.extend(variants(stream));
    for options in &runs {
        for format in ["damf", "adm"] {
            if !applies(format, options) {
                continue;
            }
            let report = out.join("loss.json");
            let _ = std::fs::remove_file(&report);
            let base = out.join(format);
            let output = Command::new(env!("CARGO_BIN_EXE_oadec"))
                .arg("decode")
                .arg(path)
                .args(["--format", format])
                .args(options)
                .arg("--loss-report")
                .arg(&report)
                .arg("-o")
                .arg(&base)
                .current_dir(manifest_dir())
                .output()
                .expect("run oadec");
            let mut shown = vec!["decode", stream, "--format", format];
            shown.extend(options.iter());
            shown.extend(["--loss-report", "<out>/loss.json", "-o", "<out>/x"]);
            writeln!(t, "$ oadec {}", shown.join(" ")).unwrap();
            match output.status.code() {
                Some(code) => writeln!(t, "exit {code}").unwrap(),
                None => writeln!(t, "no exit code").unwrap(),
            }
            let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
            let lines = ledger_lines(&stderr);
            if lines.is_empty() {
                t.push_str("[stderr ledger] none\n");
            } else {
                t.push_str("[stderr ledger]\n");
                for line in lines {
                    writeln!(t, "{line}").unwrap();
                }
            }
            match std::fs::read(&report) {
                Ok(bytes) => {
                    let value: Value = serde_json::from_slice(&bytes)
                        .unwrap_or_else(|e| panic!("{stream} {format} {options:?}: {e}"));
                    assert_valid(&value, &format!("{stream} {format} {options:?}"));
                    // as written, byte for byte: the layout is part of what a reader meets
                    t.push_str("[loss report]\n");
                    t.push_str(&String::from_utf8_lossy(&bytes).replace("\r\n", "\n"));
                }
                Err(_) => t.push_str("[loss report] not written\n"),
            }
            t.push('\n');
        }
    }
    t
}

/// The example of the TrueHD description (section 4.4) that `cli_isf.rs`
/// writes: C, LFE, the ten channels of SR7.3.0.0 and two objects, declared
/// by the major sync; no object metadata.
#[path = "support/isf.rs"]
mod isf;
use isf::write_isf_stream;

fn hold(name: &str, actual: &str) {
    let path = golden_dir().join(name);
    if blessing() {
        std::fs::create_dir_all(golden_dir()).unwrap();
        let before = std::fs::read_to_string(&path)
            .map(|t| t.replace("\r\n", "\n"))
            .ok();
        let said = match before.as_deref() {
            Some(b) if b == actual => "unchanged",
            Some(_) => "CHANGED",
            None => "new",
        };
        std::fs::write(&path, actual).unwrap();
        panic!(
            "OADEC_BLESS=1: recorded {name} ({said}); this run checked nothing. \
             Read `git diff` and run again without OADEC_BLESS."
        );
    }
    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| {
            panic!(
                "{} cannot be read ({e}); a report with nothing to compare with is not a pass. \
                 OADEC_BLESS=1 records one.",
                path.display()
            )
        })
        .replace("\r\n", "\n");
    if golden == actual {
        return;
    }
    let (mut want, mut got) = (golden.lines(), actual.lines());
    let mut line = 1;
    loop {
        match (want.next(), got.next()) {
            (Some(w), Some(g)) if w == g => line += 1,
            (w, g) => panic!(
                "{name} differs from this run at line {line}:\n  recorded: {}\n  this run: {}\n\
                 A loss report changes only with a schema and a list of the differences \
                 approved (round 5, P3); if it is meant, OADEC_BLESS=1 records it.",
                w.unwrap_or("<the record ends>"),
                g.unwrap_or("<the record ends>")
            ),
        }
    }
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-loss-report-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn check(stream: &str) {
    assert!(STREAMS.contains(&stream), "{stream} is not in STREAMS");
    let out = temp(&golden_name(stream).replace(".txt", ""));
    let path = if stream.contains('/') {
        PathBuf::from(stream)
    } else {
        let p = out.join(stream);
        write_isf_stream(&p);
        p
    };
    let text = record(stream, &path, &out);
    std::fs::remove_dir_all(&out).ok();
    hold(&golden_name(stream), &text);
}

macro_rules! goldens {
    ($($test:ident => $stream:literal),+ $(,)?) => {
        $(
            #[test]
            fn $test() {
                check($stream);
            }
        )+

        const COVERED: &[&str] = &[$($stream),+];
    };
}

goldens! {
    authored_scene_ec3 => "tests/fixtures/authored-scene.ec3",
    authored_scene_mlp => "tests/fixtures/authored-scene.mlp",
    mlp_41_48k => "tests/fixtures/mlp-41-48k.mlp",
    mlp_51_96k => "tests/fixtures/mlp-51-96k.mlp",
    mlp_quad_48k => "tests/fixtures/mlp-quad-48k.mlp",
    mlp_stereo_44k => "tests/fixtures/mlp-stereo-44k.mlp",
    truehd_20_176k => "tests/fixtures/truehd-20-176k.thd",
    truehd_20_192k => "tests/fixtures/truehd-20-192k.thd",
    truehd_20_44k => "tests/fixtures/truehd-20-44k.thd",
    truehd_51_88k => "tests/fixtures/truehd-51-88k.thd",
    ac3_20_coupled => "../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3",
    eac3_20_32000 => "../oadec-eac3/tests/fixtures/eac3-20-32000.ec3",
    eac3_20_44100 => "../oadec-eac3/tests/fixtures/eac3-20-44100.ec3",
    eac3_20_48000 => "../oadec-eac3/tests/fixtures/eac3-20-48000.ec3",
    eac3_20_coupled => "../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3",
    eac3_30 => "../oadec-eac3/tests/fixtures/eac3-30.ec3",
    eac3_31 => "../oadec-eac3/tests/fixtures/eac3-31.ec3",
    eac3_50 => "../oadec-eac3/tests/fixtures/eac3-50.ec3",
    eac3_51_hybrid_coupled => "../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3",
    eac3_71_coupled => "../oadec-eac3/tests/fixtures/eac3-71-coupled.ec3",
    eac3_71_tones => "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3",
    joc_512_tones => "../oadec-eac3/tests/fixtures/joc-512-tones.ec3",
    isf_sr7_3_0_0 => "isf-sr7.3.0.0.thd",
}

/// A stream added to either fixture directory and to no golden here would be
/// one whose report nothing holds.
#[test]
fn every_fixture_stream_has_a_golden() {
    let mut found: Vec<String> = Vec::new();
    for dir in ["tests/fixtures", "../oadec-eac3/tests/fixtures"] {
        for e in std::fs::read_dir(manifest_dir().join(dir)).expect("a fixture directory") {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            if [".ec3", ".ac3", ".mlp", ".thd"]
                .iter()
                .any(|x| name.ends_with(x))
            {
                found.push(format!("{dir}/{name}"));
            }
        }
    }
    found.sort();
    let mut listed: Vec<String> = STREAMS
        .iter()
        .filter(|s| s.contains('/'))
        .map(|s| (*s).to_string())
        .collect();
    listed.sort();
    assert_eq!(
        found, listed,
        "the fixture directories and STREAMS disagree"
    );
    let mut covered: Vec<&str> = COVERED.to_vec();
    covered.sort_unstable();
    let mut all: Vec<&str> = STREAMS.to_vec();
    all.sort_unstable();
    assert_eq!(covered, all, "a stream of STREAMS has no test");
}

/// A golden nothing writes any more would stay and be read as coverage.
#[test]
fn every_golden_belongs_to_a_stream() {
    assert!(
        !blessing(),
        "OADEC_BLESS=1: the golden directory was not checked; run again without it"
    );
    let mut wanted: Vec<String> = STREAMS.iter().map(|s| golden_name(s)).collect();
    wanted.sort();
    let mut found: Vec<String> = std::fs::read_dir(golden_dir())
        .expect("the golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    assert_eq!(found, wanted, "tests/loss-golden and the tests disagree");
}
