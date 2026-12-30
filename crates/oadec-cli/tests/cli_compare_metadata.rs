//! `oadec compare A --metadata B`: a stream and the set made of it are equal,
//! and what an edit makes of a set is told by its name (docs/compare-metadata.md).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
#[path = "support/schema.rs"]
mod schema;

const SCHEMA: &str = include_str!("../../../docs/schemas/compare-metadata.schema.json");
const STREAMS: [&str; 2] = ["authored-scene.mlp", "authored-scene.ec3"];

/// A folder of a test, which is also the temporary folder of what it runs.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("oadec-metadata-test-{}-{n}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(path.join("tmp")).unwrap();
        Self(path)
    }

    fn at(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn oadec(&self, args: &[&str]) -> Output {
        let tmp = self.0.join("tmp");
        let mut command = Command::new(env!("CARGO_BIN_EXE_oadec"));
        let command = command
            .args(args)
            .env("TMP", &tmp)
            .env("TEMP", &tmp)
            .env("TMPDIR", &tmp);
        let done = command.output().unwrap();
        assert_eq!(
            fs::read_dir(&tmp).unwrap().count(),
            0,
            "a file is left: {args:?}"
        );
        done
    }

    /// The JSON of a comparison, held to the schema and to the exit code.
    fn compare(&self, a: &str, b: &str, options: &[&str]) -> Value {
        let mut args = vec!["compare", a, "--metadata", b, "--json"];
        args.extend(options);
        let done = self.oadec(&args);
        let report: Value = serde_json::from_slice(&done.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&done.stderr)));
        let root: Value = serde_json::from_str(SCHEMA).unwrap();
        let mut errors = Vec::new();
        schema::validate(&root, &root, &report, "$", &mut errors);
        assert!(errors.is_empty(), "{errors:?}: {report}");
        assert_eq!(report["exit_code"], done.status.code().unwrap());
        let equal = report["verdict"] == "equal";
        assert_eq!(equal, report["differences"] == json!([]), "{report}");
        report
    }

    /// The text of a comparison that ends with `code`.
    fn text(&self, a: &str, b: &str, options: &[&str], code: i32) -> String {
        let mut args = vec!["compare", a, "--metadata", b];
        args.extend(options);
        let done = self.oadec(&args);
        assert_eq!(done.status.code(), Some(code), "{done:?}");
        let text = if code == 2 { done.stderr } else { done.stdout };
        String::from_utf8(text).unwrap()
    }

    /// Writes the set `name` of `scene`, without audio.
    fn set(&self, name: &str, scene: &Scene) -> String {
        let atmos = self.at(&format!("{name}.atmos"));
        let mut header = format!(
            "\
version: 0.5.1
presentations:
  - type: home
    metadata: {name}.atmos.metadata
    audio: {name}.atmos.audio
    fps: 24
    bedInstances:
      - channels:
"
        );
        for (id, channel) in &scene.bed {
            write!(
                header,
                "          - channel: {channel}\n            ID: {id}\n"
            )
            .unwrap();
        }
        writeln!(header, "    objects:").unwrap();
        for id in &scene.objects {
            writeln!(header, "      - ID: {id}").unwrap();
        }
        let mut events = String::new();
        writeln!(events, "sampleRate: 48000\nevents:").unwrap();
        for (id, sample, fields) in &scene.events {
            write!(events, "  - ID: {id}\n    samplePos: {sample}\n").unwrap();
            for field in fields.split("; ") {
                writeln!(events, "    {field}").unwrap();
            }
        }
        fs::write(format!("{atmos}.metadata"), events).unwrap();
        fs::write(&atmos, header).unwrap();
        atmos
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// Three objects over an LFE, each at a new place some twenty times, at
/// samples and places of its own.
#[derive(Clone)]
struct Scene {
    bed: Vec<(u32, &'static str)>,
    objects: Vec<u32>,
    events: Vec<(u32, u64, String)>,
}

impl Scene {
    fn new() -> Self {
        let mut events = vec![(3, 0, "active: true; gain: 0; rampLength: 0".to_owned())];
        for id in 10..13u64 {
            let mut sample = 0;
            for k in 0..20u64 {
                let x = ((k * (id + 3) * 7 + id) % 19) as f64 / 9.0 - 1.0;
                let y = ((k * (id + 1) * 5 + 3 * id) % 17) as f64 / 8.0 - 1.0;
                let mut fields = format!("pos: [{x:.4}, {y:.4}, 0]; rampLength: 1536");
                if k == 0 {
                    fields.push_str("; active: true; gain: 0; size: 0.0");
                }
                events.push((id as u32, sample, fields));
                sample += 9000 + (k * k * 977 + id * 1409) % 7001;
            }
        }
        // past the last place of any
        events.push((10, 400_000, "gain: 0".into()));
        events.sort_by_key(|e| e.1);
        Self {
            bed: vec![(3, "LFE")],
            objects: vec![10, 11, 12],
            events,
        }
    }

    fn with(mut self, id: u32, sample: u64, fields: &str) -> Self {
        self.events.push((id, sample, fields.into()));
        self
    }
}

fn differences(report: &Value) -> Vec<&str> {
    let kinds = report["differences"].as_array().unwrap().iter();
    kinds.map(|kind| kind.as_str().unwrap()).collect()
}

/// The element of `report` that is object `id` of A.
fn object(report: &Value, id: u32) -> &Value {
    let elements = report["elements"].as_array().unwrap();
    elements.iter().find(|e| e["a"] == id).unwrap()
}

#[test]
fn r21_p6_a_stream_and_its_own_set_are_equal() {
    for name in STREAMS {
        let dir = Dir::new();
        let stream = fixture(name);
        for options in [&[][..], &["--metadata-only"]] {
            let base = dir.at(&format!("own{}", options.len()));
            let mut args = vec!["decode", &stream, "-o", &base, "--format", "damf"];
            args.extend(options);
            assert_eq!(dir.oadec(&args).status.code(), Some(0));
            let set = format!("{base}.atmos");
            for (a, b) in [(&stream, &set), (&set, &stream)] {
                let report = dir.compare(a, b, &[]);
                assert_eq!(report["verdict"], "equal", "{report}");
                assert_eq!(report["exit_code"], 0);
                assert_eq!(report["time_share"], 0.0);
                assert!(report["elements"].as_array().unwrap().len() > 10);
                for element in report["elements"].as_array().unwrap() {
                    for field in ["position", "gain_db", "size"] {
                        assert_eq!(element[field]["largest"], 0.0);
                    }
                }
            }
            let audio = dir.compare(&stream, &set, &[])["b"]["samples"].is_u64();
            assert_eq!(
                audio,
                options.is_empty(),
                "a set without audio has no length"
            );
        }
    }
}

#[test]
fn r21_p6_a_track_is_compared_as_its_stream() {
    let dir = Dir::new();
    let stream = fixture(STREAMS[1]);
    let bytes = fs::read(&stream).unwrap();
    let frames = mkv::frames(&bytes, false);
    let blocks: Vec<_> = (frames.iter().enumerate())
        .map(|(k, frame)| mkv::simple(2, 32 * k as i16, mkv::Lacing::None, &[frame]))
        .collect();
    let tracks = [
        mkv::track(1, mkv::AUDIO, "A_AC3", &[]),
        mkv::track(2, mkv::AUDIO, "A_EAC3", &[]),
    ];
    let film = dir.at("film.mkv");
    fs::write(&film, mkv::file(&tracks, &[mkv::cluster(0, &blocks)])).unwrap();
    let report = dir.compare(&stream, &film, &["--metadata-track", "2"]);
    assert_eq!(report["verdict"], "equal", "{report}");
    let report = dir.compare(&film, &stream, &["--track", "2"]);
    assert_eq!(report["verdict"], "equal", "{report}");
    // the track of one file is not that of the other
    dir.text(&stream, &film, &["--track", "2"], 2);
    let set = dir.set("m", &Scene::new());
    let said = dir.text(&set, &set, &["--track", "2"], 2);
    assert!(said.contains("no Matroska file"), "{said}");

    // cut in its last block, either file fails the run
    let whole = fs::read(&film).unwrap();
    fs::write(&film, &whole[..whole.len() - 100]).unwrap();
    for (a, b, track) in [
        (&stream, &film, "--metadata-track"),
        (&film, &stream, "--track"),
    ] {
        let report = dir.compare(a, b, &[track, "2"]);
        assert_eq!(report["exit_code"], 7);
        let side = if a == &film { "a" } else { "b" };
        let faults = report[side]["faults"].to_string();
        assert!(faults.contains("cut in the Matroska file"), "{report}");
    }
}

/// A position that is another for a while: the object, the place, the values
/// and the share of the time.
#[test]
fn r21_p6_a_moved_position_is_named() {
    let dir = Dir::new();
    let mut scene = Scene::new();
    let a = dir.set("a", &scene);
    let (at, next) = {
        let of: Vec<_> = scene
            .events
            .iter()
            .filter(|e| e.0 == 11)
            .map(|e| e.1)
            .collect();
        (of[5], of[6])
    };
    let moved = scene
        .events
        .iter_mut()
        .find(|e| e.0 == 11 && e.1 == at)
        .unwrap();
    moved.2 = moved.2.replace(", 0];", ", 0.5];");
    let b = dir.set("b", &scene);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["position"]);
    let element = object(&report, 11);
    let position = &element["position"];
    assert_eq!(position["largest"], 0.5);
    assert_eq!(position["sample"], at + 1536, "the end of the ramp");
    assert_eq!(
        (&position["a"][2], &position["b"][2]),
        (&json!(0.0), &json!(0.5))
    );
    // from 0.001 on the way there to 0.001 on the way back
    let span = report["compared"]["samples"].as_f64().unwrap();
    let samples = position["time_share"].as_f64().unwrap() * span;
    let held = (next + 1536 - at) as f64;
    assert!(
        (held - 10.0..held).contains(&samples),
        "{samples} of {held}"
    );
    let mean = position["mean"].as_f64().unwrap() * span;
    assert!((mean - 0.5 * (next - at) as f64).abs() < 1.0, "{mean}");
    for other in [10, 12] {
        assert_eq!(object(&report, other)["time_share"], 0.0);
    }
    assert_eq!(report["shift"]["found"], true);
    assert_eq!(report["shift"]["samples"], 0);
    assert_eq!(report["better_map"], Value::Null);
    let said = dir.text(&a, &b, &[], 7);
    let lines: Vec<_> = said.lines().collect();
    assert!(
        lines[0].starts_with("Result:   DIFFERENT in position: 1 of 4 elements"),
        "{said}"
    );
    assert!(said.contains("\nobject 11: "), "{said}");
    assert!(!said.contains("\nobject 10: "), "{said}");
    assert!(said.contains("\nShift:    none ("), "{said}");
    assert!(dir.text(&a, &a, &[], 0).starts_with("Result:   EQUAL"));
}

#[test]
fn r21_p6_a_gain_a_size_and_an_activity_are_named() {
    let dir = Dir::new();
    let a = dir.set("a", &Scene::new());
    let named = |sample: u64, fields: &str, id: u32| {
        let b = dir.set("b", &Scene::new().with(id, sample, fields));
        dir.compare(&a, &b, &[])
    };
    let report = named(200_000, "gain: -6; rampLength: 0", 12);
    assert_eq!(differences(&report), ["gain"]);
    let gain = &object(&report, 12)["gain_db"];
    assert!((gain["largest"].as_f64().unwrap() - 6.0).abs() < 1e-9);
    assert_eq!(
        (&gain["sample"], &gain["a"]),
        (&json!(200_000), &json!(0.0))
    );

    // silence is no number, and -100 dB for the difference
    let report = named(200_000, "gain: -inf; rampLength: 0", 12);
    let gain = &object(&report, 12)["gain_db"];
    assert_eq!(
        (&gain["largest"], &gain["b"]),
        (&json!(100.0), &Value::Null)
    );
    let report = named(200_000, "gain: 0.04; rampLength: 0", 12);
    assert_eq!(report["verdict"], "equal", "less than counts");

    let report = named(200_000, "size: 0.25; rampLength: 0", 12);
    assert_eq!(differences(&report), ["size"]);
    assert_eq!(object(&report, 12)["size"]["largest"], 0.25);

    let report = named(300_000, "active: false", 12);
    assert_eq!(differences(&report), ["activity"]);
    let span = report["compared"]["samples"].as_f64().unwrap();
    let activity = &object(&report, 12)["activity"];
    assert_eq!(activity["sample"], 300_000);
    assert_eq!(activity["time_share"], (span - 300_000.0) / span);

    // a bed channel is an element too
    let report = named(300_000, "gain: 3", 3);
    assert_eq!(differences(&report), ["gain"]);
    assert_eq!(object(&report, 3)["bed"], "LFE");
}

#[test]
fn r21_p6_exchanged_objects_are_told_and_not_exchanged_back() {
    let dir = Dir::new();
    let mut scene = Scene::new();
    let a = dir.set("a", &scene);
    for event in &mut scene.events {
        event.0 = [event.0, 11, 10][usize::from(event.0 == 10) + 2 * usize::from(event.0 == 11)];
    }
    let b = dir.set("b", &scene);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["position"]);
    assert_eq!(report["better_map"], "10=11,11=10");
    assert_eq!(report["map"][0], json!({"a": 10, "b": 10}), "not applied");
    let said = dir.text(&a, &b, &[], 7);
    assert!(said.contains("not applied: --map 10=11,11=10\n"), "{said}");
    for map in ["10=11,11=10", "10=11"] {
        let report = dir.compare(&a, &b, &["--map", map]);
        assert_eq!(report["verdict"], "equal", "{report}");
        assert_eq!(report["map"][0], json!({"a": 10, "b": 11}));
    }
    let said = dir.text(&a, &b, &["--map", "10=99"], 2);
    assert!(
        said.contains("object 99") && said.contains("10 11 12"),
        "{said}"
    );
}

#[test]
fn r21_p6_a_shift_is_measured_and_not_applied() {
    let dir = Dir::new();
    let scene = Scene::new();
    let a = dir.set("a", &scene);
    let mut late = scene.clone();
    for event in late.events.iter_mut().filter(|e| e.1 > 0) {
        event.1 += 1237;
    }
    let b = dir.set("b", &late);
    for (a, b, by) in [(&a, &b, 1237), (&b, &a, -1237)] {
        let report = dir.compare(a, b, &[]);
        assert_eq!(differences(&report), ["position"]);
        assert_eq!(report["offset"], 0);
        let shift = &report["shift"];
        assert_eq!(
            (&shift["found"], &shift["samples"]),
            (&json!(true), &json!(by))
        );
        assert_eq!(shift["matched_share"], 1.0);
        assert_eq!(shift["time_share_with_it"], 0.0);
        let said = dir.text(a, b, &[], 7);
        let way = if by > 0 { "later" } else { "earlier" };
        assert!(
            said.contains(&format!("B is 1237 samples {way} than A")),
            "{said}"
        );
        let report = dir.compare(a, b, &["--offset", &by.to_string()]);
        assert_eq!(report["verdict"], "equal", "{report}");
        // half of the way there, what is left is told on top of it
        let report = dir.compare(a, b, &["--offset", &(by - 1000).to_string()]);
        assert_eq!(report["shift"]["samples"], by, "{report}");
        let said = dir.text(a, b, &["--offset", &(by - 1000).to_string()], 7);
        assert!(
            said.contains(&format!("with --offset {by}, 0.00 %")),
            "{said}"
        );
    }
    let stream = fixture(STREAMS[0]);
    let said = dir.text(&stream, &stream, &["--offset", "96000"], 2);
    assert!(said.contains("no time in common"), "{said}");
}

/// Metadata that stands still, or does the same again and again, shows no
/// shift, and none is told.
#[test]
fn r21_p6_a_shift_that_cannot_be_known_is_not_told() {
    let dir = Dir::new();
    let mut still = Scene::new();
    still.events.retain(|e| e.1 == 0);
    let a = dir.set("a", &still);
    let b = dir.set(
        "b",
        &still
            .clone()
            .with(10, 50_000, "pos: [1, 1, 1]; rampLength: 0"),
    );
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(report["shift"]["reason"], "few_changes");
    let said = dir.text(&a, &b, &[], 7);
    assert!(
        said.contains("Shift:    not determined: the metadata changes too seldom"),
        "{said}"
    );

    let moves = |count: u64, late: u64| {
        let mut scene = still.clone().with(10, 900_000, "gain: 0");
        for k in 1..=count {
            let x = k as f64 / 5.0 - 1.0;
            let fields = format!("pos: [{x}, 0, 0]; rampLength: 0");
            scene = scene.with(10, 10_000 * k + 1000 * (k * k % 7) + late, &fields);
        }
        dir.set(&format!("m{count}-{late}"), &scene)
    };
    let of = |a: &str, b: &str| dir.compare(a, b, &[])["shift"].clone();
    assert_eq!(of(&moves(7, 0), &moves(7, 500))["reason"], "few_changes");
    let eight = of(&moves(8, 0), &moves(8, 500));
    assert_eq!(
        (&eight["found"], &eight["samples"]),
        (&json!(true), &json!(500))
    );
    assert_eq!(of(&a, &moves(8, 0))["reason"], "few_changes", "of A");

    let to_and_fro = |late: u64| {
        let mut scene = still.clone();
        for k in 1..60 {
            let x = if k % 2 == 0 { -1 } else { 1 };
            scene = scene.with(
                10,
                8000 * k + late,
                &format!("pos: [{x}, 0, 0]; rampLength: 0"),
            );
        }
        scene
    };
    let a = dir.set("a", &to_and_fro(0));
    let b = dir.set("b", &to_and_fro(1000));
    let report = dir.compare(&a, &b, &[]);
    let shift = &report["shift"];
    assert_eq!(
        (&shift["found"], &shift["reason"]),
        (&json!(false), &json!("repeats"))
    );
    assert_eq!(
        shift["samples"], 1000,
        "the one with the most arrivals is said"
    );
    let said = dir.text(&a, &b, &[], 7);
    assert!(
        said.contains("not determined: the metadata repeats"),
        "{said}"
    );

    // half of the objects late, and half not
    let mut torn = Scene::new();
    let a = dir.set("a", &torn);
    for event in torn.events.iter_mut().filter(|e| e.1 > 0 && e.0 != 10) {
        event.1 += 700 * u64::from(event.0 - 10);
    }
    let b = dir.set("b", &torn);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(report["shift"]["reason"], "none_fits", "{report}");
}

#[test]
fn r21_p6_a_missing_object_is_named() {
    let dir = Dir::new();
    let mut scene = Scene::new();
    let a = dir.set("a", &scene);
    scene.objects.remove(1);
    scene.events.retain(|e| e.0 != 11);
    let b = dir.set("b", &scene);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["position", "objects"]);
    assert_eq!(
        report["objects_only_in_a"],
        json!(["12"]),
        "by order the last has no partner"
    );
    assert_eq!(report["objects_only_in_b"], json!([]));
    let map = report["better_map"].as_str().unwrap();
    assert!(map.contains("11=none"), "{map}");
    let report = dir.compare(&a, &b, &["--map", map]);
    assert_eq!(differences(&report), ["objects"]);
    assert_eq!(report["objects_only_in_a"], json!(["11"]));
    assert_eq!(report["time_share"], 0.0);
    let said = dir.text(&a, &b, &["--map", map], 7);
    assert!(said.contains("Only in A: object 11\n"), "{said}");
    let report = dir.compare(&b, &a, &[]);
    assert_eq!(report["objects_only_in_b"], json!(["12"]));
}

#[test]
fn r21_p6_a_bed_and_a_length_are_differences_of_their_own() {
    let dir = Dir::new();
    let mut scene = Scene::new();
    let a = dir.set("a", &scene);
    scene.bed = vec![(2, "C"), (3, "LFE")];
    let b = dir.set("b", &scene);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["bed"]);
    assert_eq!(report["bed_only_in_b"], json!(["C"]));
    assert_eq!(report["bed_only_in_a"], json!([]));

    let [a, b] = STREAMS.map(fixture);
    let report = dir.compare(&a, &b, &[]);
    assert!(differences(&report).contains(&"length"), "{report}");
    let shorter = report["a"]["samples"].as_u64().unwrap();
    let longer = report["b"]["samples"].as_u64().unwrap();
    assert!(shorter < longer);
    assert_eq!(report["compared"]["samples"], shorter);
    let said = dir.text(&a, &b, &[], 7);
    let by = longer - shorter;
    assert!(
        said.contains(&format!("B is {by} samples longer than A")),
        "{said}"
    );
    let said = dir.text(&b, &a, &[], 7);
    assert!(
        said.contains(&format!("B is {by} samples shorter than A")),
        "{said}"
    );
}

/// An object with metadata from later on is not taken to be where it is told
/// to be then.
#[test]
fn r21_p6_time_with_metadata_on_one_side_alone_differs() {
    let dir = Dir::new();
    let scene = Scene::new();
    let a = dir.set("a", &scene);
    let mut late = scene.clone();
    let first = late.events.iter_mut().find(|e| e.0 == 12).unwrap();
    first.1 = 4800;
    let b = dir.set("b", &late);
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["metadata"]);
    let span = report["compared"]["samples"].as_f64().unwrap();
    let alone = &object(&report, 12)["metadata"];
    assert_eq!(
        (&alone["sample"], &alone["time_share"]),
        (&json!(0), &json!(4800.0 / span))
    );
}

#[test]
fn r21_p6_events_out_of_the_order_of_time_are_sorted() {
    let dir = Dir::new();
    let mut scene = Scene::new();
    let a = dir.set("a", &scene);
    // element by element
    scene.events.sort_by_key(|e| (e.0, e.1));
    let b = dir.set("b", &scene);
    assert_eq!(dir.compare(&a, &b, &[])["verdict"], "equal");
}

/// A stream with a damaged frame fails the run, equal or not.
#[test]
fn r21_p6_a_fault_of_a_stream_fails_the_run() {
    let dir = Dir::new();
    let stream = fixture(STREAMS[1]);
    let mut bytes = fs::read(&stream).unwrap();
    let last = bytes.len() - 40;
    bytes[last] ^= 0x55;
    let damaged = dir.at("damaged.ec3");
    fs::write(&damaged, bytes).unwrap();
    let report = dir.compare(&damaged, &damaged, &[]);
    assert_eq!(
        (&report["verdict"], &report["exit_code"]),
        (&json!("equal"), &json!(7))
    );
    for side in ["a", "b"] {
        assert_ne!(report[side]["faults"], json!([]), "{report}");
    }
}

#[test]
fn r21_p6_what_cannot_be_compared_is_refused() {
    let dir = Dir::new();
    let set = dir.set("m", &Scene::new());
    let stream = fixture(STREAMS[0]);
    let adm = dir.at("adm");
    let args = ["decode", &stream, "-o", &adm, "--format", "adm"];
    assert_eq!(dir.oadec(&args).status.code(), Some(0));
    let said = dir.text(&set, &format!("{adm}.wav"), &[], 2);
    assert!(said.contains("reads no ADM"), "{said}");
    let audio = dir.at("m.atmos.audio");
    fs::write(&audio, b"caff\0\x01\0\0").unwrap();
    let said = dir.text(&audio, &set, &[], 2);
    assert!(said.contains("name its .atmos file"), "{said}");
    fs::remove_file(&audio).unwrap();
    let said = dir.text("-", "-", &[], 2);
    assert!(said.contains("takes two"), "{said}");

    let refused = |scene: &Scene, says: &str| {
        let b = dir.set("wrong", scene);
        let said = dir.text(&set, &b, &[], 2);
        assert!(said.contains(says), "{said}");
    };
    let mut scene = Scene::new();
    scene.objects.push(13);
    refused(&scene.clone().with(13, 0, "gain: 0"), "gives no position");
    refused(
        &Scene::new().with(14, 0, "gain: 0"),
        "no element of the ID 14",
    );
    refused(&Scene::new().with(10, 9, "gain: loud"), "master-check");
    refused(&Scene::new().with(10, 9, "gain"), "master-check");
    scene.objects = vec![10, 11, 12, 12];
    refused(&scene, "a second element of the ID 12");
    let slow = dir.set("slow", &Scene::new());
    let events = Path::new(&slow).with_extension("atmos.metadata");
    let text = fs::read_to_string(&events).unwrap();
    fs::write(&events, text.replace("48000", "96000")).unwrap();
    let said = dir.text(&set, &slow, &[], 2);
    assert!(said.contains("on one clock"), "{said}");

    // audio that is not that of the events, or is cut
    let own = dir.at("own");
    let args = ["decode", &stream, "-o", &own, "--format", "damf"];
    assert_eq!(dir.oadec(&args).status.code(), Some(0));
    let events = format!("{own}.atmos.metadata");
    let text = fs::read_to_string(&events).unwrap();
    assert!(text.contains("sampleRate: 48000"));
    let fast = text.replace("sampleRate: 48000", "sampleRate: 96000");
    fs::write(&events, fast).unwrap();
    let said = dir.text(&format!("{own}.atmos"), &set, &[], 2);
    assert!(said.contains("the audio is at 48000 Hz"), "{said}");
    fs::write(&events, text).unwrap();
    let audio = format!("{own}.atmos.audio");
    let bytes = fs::read(&audio).unwrap();
    fs::write(&audio, &bytes[..bytes.len() / 2]).unwrap();
    let said = dir.text(&format!("{own}.atmos"), &set, &[], 2);
    assert!(said.contains("master-check"), "{said}");

    // an option of the comparison of samples, and one of this without it
    for args in [
        &["compare", &set, "--metadata", &set, "-r", &set][..],
        &["compare", &set, "--metadata", &set, "-p", "2"],
        &["compare", &set, "-r", &set, "--offset", "1"],
        &["compare", &set, "-r", &set, "--json"],
        &["compare", &set],
    ] {
        assert_eq!(dir.oadec(args).status.code(), Some(2), "{args:?}");
    }
    // a run that failed has its document
    let done = dir.oadec(&["compare", &set, "--metadata", &dir.at("none"), "--json"]);
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(
        (&report["verdict"], &report["exit_code"]),
        (&json!("failed"), &json!(2))
    );
}
