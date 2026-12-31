//! `oadec compare A --metadata B`: a stream and the set made of it are equal,
//! and what an edit makes of a set is told by its name (docs/compare-metadata.md).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use mp4_film::mkv;
use serde_json::{Value, json};

#[path = "../../oadec-engine/tests/support/mp4_film.rs"]
mod mp4_film;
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

/// The set at `atmos` with `from` in its events made `to`.
fn change(atmos: &str, from: &str, to: &str) {
    let events = format!("{atmos}.metadata");
    let text = fs::read_to_string(&events).unwrap();
    assert!(text.contains(from), "{from}");
    fs::write(events, text.replacen(from, to, 1)).unwrap();
}

/// Gives the set at `atmos` audio: `frames` silent samples of `channels`.
fn silence(atmos: &str, channels: u32, frames: usize) {
    let mut caf = b"caff\0\x01\0\0desc\0\0\0\0\0\0\0\x20".to_vec();
    caf.extend(48_000f64.to_be_bytes());
    caf.extend(b"lpcm");
    for word in [0, 3 * channels, 1, channels, 24] {
        caf.extend(word.to_be_bytes());
    }
    let audio = vec![0; 3 * channels as usize * frames];
    caf.extend(b"data");
    caf.extend((4 + audio.len() as u64).to_be_bytes());
    caf.extend([0; 4]);
    caf.extend(audio);
    fs::write(format!("{atmos}.audio"), caf).unwrap();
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

/// Object 10 alone, over an LFE that says nothing.
fn alone() -> Scene {
    Scene {
        bed: vec![(3, "LFE")],
        objects: vec![10],
        events: Vec::new(),
    }
}

const START: &str = "active: true; gain: 0; size: 0.0; rampLength: 0";

/// Object 10 on its way to and fro at times that do not repeat: each move as
/// the events that `path` gives for it, by sample from its start and part.
fn to_and_fro(path: &[(u64, f64)], ramp: u32, gain: f64) -> Scene {
    let first = format!("pos: [-1, 1, 0]; active: true; gain: {gain}; size: 0; rampLength: {ramp}");
    let mut scene = alone().with(10, 0, &first);
    let mut at = 9000;
    for k in 0..15u64 {
        let way = if k % 2 == 0 { 1.0 } else { -1.0 };
        for (late, part) in path {
            let x = way * (2.0 * part - 1.0);
            scene = scene.with(10, at + late, &format!("pos: [{x:.6}, 1, 0]"));
        }
        at += 11_000 + (k * k * 1777) % 9001;
    }
    scene.with(10, at, &format!("gain: {gain}"))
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
    assert!(said.contains("no Matroska or MP4 file"), "{said}");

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
        let done = dir.oadec(&["compare", a, "--metadata", b, track, "2"]);
        let said = String::from_utf8(done.stderr).unwrap();
        let integrity = said.lines().filter(|line| line.contains("integrity: "));
        let of_the_file = integrity.filter(|line| line.contains("cut in the Matroska file"));
        assert_eq!(of_the_file.count(), 1, "{said}");
    }
}

/// A track of an MP4 file is compared as that of a Matroska file is, on
/// either side, and what is wrong with its file is said once.
#[test]
fn r21_p5_a_track_of_an_mp4_file_is_compared_as_its_stream() {
    use mp4_film::{TRACK, film, missized, mp4, sound};
    let dir = Dir::new();
    let track = TRACK.to_string();
    for name in STREAMS {
        let stream = fixture(name);
        let of = sound(name, &fs::read(&stream).unwrap());
        let film_at = dir.at("film.mp4");
        fs::write(&film_at, film(&of)).unwrap();
        for (a, b, wanted) in [
            (&stream, &film_at, "--metadata-track"),
            (&film_at, &stream, "--track"),
        ] {
            let report = dir.compare(a, b, &[wanted, &track]);
            assert_eq!(report["verdict"], "equal", "{report}");
            assert_eq!(report["exit_code"], 0, "{report}");
        }
        let behind = [film(&of), mp4::sized(b"free", 3, &[0; 40])].concat();
        for (bytes, words) in [
            (film(&missized(&of, 7)), "damaged places in the MP4 file"),
            (behind, "damaged place in the MP4 file, behind the track"),
        ] {
            fs::write(&film_at, bytes).unwrap();
            for (a, b, side) in [(&stream, &film_at, "b"), (&film_at, &stream, "a")] {
                let report = dir.compare(a, b, &[]);
                assert_eq!(report["exit_code"], 7, "{report}");
                let faults = report[side]["faults"].to_string();
                assert_eq!(faults.matches(words).count(), 1, "{report}");
                let done = dir.oadec(&["compare", a, "--metadata", b]);
                let said = String::from_utf8(done.stderr).unwrap();
                let integrity = said.lines().filter(|line| line.contains("integrity: "));
                let of_the_file = integrity.filter(|line| line.contains(words));
                assert_eq!(of_the_file.count(), 1, "{said}");
            }
        }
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
        said.contains("Shift:    not determined: the metadata comes to rest too seldom"),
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

/// What a number of a set may be is known where it is read: nothing that is
/// counted with it afterwards runs over, and no number of the JSON is null.
#[test]
fn r21_p6_numbers_no_set_has_are_refused() {
    let dir = Dir::new();
    let set = |name: &str, last: &str, fields: &str| {
        let mut scene = alone().with(10, 0, &format!("pos: [0, 0, 0]; {START}"));
        scene = scene.with(10, 7, fields);
        let atmos = dir.set(name, &scene);
        change(&atmos, "samplePos: 7", &format!("samplePos: {last}"));
        atmos
    };
    let limit = 1u64 << 48;
    for (last, fields, says) in [
        ("9223372036854775000", "gain: 0", "samplePos"),
        ("18446744073709551615", "gain: 0", "samplePos"),
        (&*limit.to_string(), "gain: 0", "samplePos"),
        (&*(limit - 9).to_string(), "rampLength: 9", "samplePos"),
        ("7", "gain: 7000", "gain"),
        ("7", "gain: 100.1", "gain"),
        ("7", "pos: [1e308, 0, 0]", "pos"),
        ("7", "pos: [0, 0, -16.1]", "pos"),
        ("7", "size: 1e308", "size"),
        ("7", "size: -16.1", "size"),
    ] {
        let wrong = set("wrong", last, fields);
        let said = dir.text(&wrong, &wrong, &[], 2);
        assert!(
            said.contains(&format!("{says} ")),
            "{last} {fields}: {said}"
        );
    }
    for (rate, code) in [("4294967295", 2), ("192001", 2), ("192000", 0)] {
        let fast = set("fast", "7", "gain: 0");
        change(&fast, "sampleRate: 48000", &format!("sampleRate: {rate}"));
        dir.text(&fast, &fast, &[], code);
    }
    // and what is just taken is counted right
    let last = (limit - 10).to_string();
    let a = set(
        "a",
        &last,
        "gain: 100; pos: [16, -16, 16]; size: 16; rampLength: 9",
    );
    let b = set(
        "b",
        &last,
        "gain: -inf; pos: [-16, 16, -16]; size: -16; rampLength: 9",
    );
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["position", "gain", "size"]);
    let element = object(&report, 10);
    assert_eq!(element["position"]["largest"], 32.0);
    assert!((element["gain_db"]["largest"].as_f64().unwrap() - 200.0).abs() < 1e-9);
    assert!(report["time_share"].as_f64().unwrap() < 1e-9);

    // sixteen objects over a time whose sum is large
    let long = |x: f64| {
        let mut scene = alone();
        scene.objects = (10..26).collect();
        for id in 10..26 {
            scene = scene.with(id, 0, &format!("pos: [{x}, 0, 0]; {START}"));
        }
        let atmos = dir.set(&format!("long{x}"), &scene.with(10, 7, "gain: 0"));
        change(&atmos, "samplePos: 7", &format!("samplePos: {}", limit - 1));
        atmos
    };
    let report = dir.compare(&long(0.0), &long(1.0), &[]);
    let share = report["time_share"].as_f64().unwrap();
    assert!((share - 16.0 / 17.0).abs() < 1e-9, "{share}");
}

/// A bed channel goes by its name, so it has one of its own.
#[test]
fn r21_p6_a_bed_channel_without_a_name_of_its_own_is_refused() {
    let dir = Dir::new();
    let b = dir.set("b", &Scene::new());
    for bed in [vec![(3, "LFE"), (4, "LFE")], vec![(3, "LFE"), (4, "")]] {
        let mut scene = Scene::new();
        scene.bed = bed;
        let a = dir.set("a", &scene);
        for (one, other) in [(&a, &b), (&b, &a)] {
            let said = dir.text(one, other, &[], 2);
            assert!(said.contains("bed channel"), "{said}");
        }
    }
}

/// Of several events at the first sample of an object, one gives its place.
#[test]
fn r21_p6_a_first_sample_may_have_its_position_in_any_event() {
    let dir = Dir::new();
    let one = alone().with(10, 0, &format!("pos: [0.5, 0, 0]; {START}"));
    let one = dir.set("one", &one);
    let place = "pos: [0.5, 0, 0]";
    for parts in [[START, place], [place, START]] {
        let two = alone().with(10, 0, parts[0]).with(10, 0, parts[1]);
        let two = dir.set("two", &two);
        assert_eq!(dir.oadec(&["master-check", &two]).status.code(), Some(0));
        assert_eq!(dir.compare(&one, &two, &[])["verdict"], "equal");
    }
    // later is too late, also where nothing comes after it
    let late = alone().with(10, 0, START);
    for late in [late.clone().with(10, 9, place), late] {
        let late = dir.set("late", &late);
        let said = dir.text(&one, &late, &[], 2);
        assert!(said.contains("gives no position"), "{said}");
    }
}

/// A bed channel is open at 0 dB from the start, and its first event moves it
/// from there.
#[test]
fn r21_p6_a_bed_channel_goes_from_0_db_over_a_ramp() {
    let dir = Dir::new();
    let place = format!("pos: [0, 0, 0]; {START}");
    let down = |scene: Scene| {
        let scene = scene.with(3, 1000, "gain: -6; rampLength: 1000");
        scene.with(3, 3000, "gain: -6").with(10, 0, &place)
    };
    let a = dir.set("a", &down(alone().with(3, 0, "gain: 0")));
    let b = dir.set("b", &down(alone()));
    assert_eq!(dir.compare(&a, &b, &[])["verdict"], "equal");
    for offset in ["500", "-500"] {
        let report = dir.compare(&a, &b, &["--offset", offset]);
        let gain = &object(&report, 3)["gain_db"];
        assert!(gain["largest"].as_f64().unwrap() < 6.0, "no jump: {report}");
    }
}

/// What lies past the end of the audio never happens, and shows no shift.
#[test]
fn r21_p6_events_past_the_end_show_no_shift() {
    let dir = Dir::new();
    let moves = |name: &str, from: u64, audio: bool| {
        let mut scene = alone().with(10, 0, &format!("pos: [0, 0, 0]; {START}"));
        for k in 0..10 {
            let x = (k as f64) / 5.0 - 1.0;
            scene = scene.with(10, from + 2500 * k, &format!("pos: [{x}, 1, 0]"));
        }
        let atmos = dir.set(name, &scene);
        if audio {
            silence(&atmos, 2, 50_000);
        }
        atmos
    };
    let a = moves("a", 25_000, true);
    for (b, audio) in [(52_000, false), (55_000, true)] {
        let b = moves("b", b, audio);
        for (one, other) in [(&a, &b), (&b, &a)] {
            let report = dir.compare(one, other, &[]);
            assert_eq!(report["shift"]["reason"], "few_changes", "{report}");
        }
        let _ = fs::remove_file(format!("{b}.audio"));
    }
    // what happens on both sides does, though the shift is longer than A
    let early = moves("early", 2000, true);
    let late = dir.set("late", &{
        let mut scene = alone().with(10, 0, &format!("pos: [0, 0, 0]; {START}"));
        for k in 0..10 {
            let x = (k as f64) / 5.0 - 1.0;
            scene = scene.with(10, 60_000 + 2500 * k, &format!("pos: [{x}, 1, 0]"));
        }
        scene
    });
    silence(&late, 2, 100_000);
    let report = dir.compare(&early, &late, &[]);
    let shift = &report["shift"];
    assert_eq!(shift["samples"], 58_000);
    assert_eq!(
        (&shift["found"], &shift["matched_share"]),
        (&json!(true), &json!(1.0))
    );
}

/// The same path is not shifted, however many events it is told in.
#[test]
fn r21_p6_a_ramp_in_two_parts_arrives_when_it_ends() {
    let dir = Dir::new();
    let a = dir.set("a", &to_and_fro(&[(0, 1.0)], 1536, 0.0));
    let b = dir.set("b", &to_and_fro(&[(0, 0.5), (768, 1.0)], 768, -0.2));
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(differences(&report), ["gain"]);
    let shift = &report["shift"];
    assert_eq!(
        (&shift["found"], &shift["samples"]),
        (&json!(true), &json!(0))
    );
}

/// A path that sets off on time and settles late is not shifted, though all
/// its arrivals are late by as much.
#[test]
fn r21_p6_a_shift_that_leaves_the_difference_is_none() {
    let dir = Dir::new();
    let path = |parts: [f64; 5]| {
        let steps: Vec<_> = (0..5).map(|k| (1536 * k, parts[k as usize])).collect();
        to_and_fro(&steps, 1536, 0.0)
    };
    let a = dir.set("a", &path([0.726, 0.919, 0.984, 1.0, 1.0]));
    let b = dir.set("b", &path([0.516, 0.806, 0.935, 0.984, 1.0]));
    let report = dir.compare(&a, &b, &[]);
    let shift = &report["shift"];
    assert_eq!(
        (&shift["found"], &shift["reason"]),
        (&json!(false), &json!("none_fits"))
    );
    assert_eq!(shift["samples"], 1536, "the candidate is said");
    let said = dir.text(&a, &b, &[], 7);
    assert!(
        said.contains("not determined: no one shift fits; +1536 samples"),
        "{said}"
    );
    let mean = |options: &[&str]| {
        let report = dir.compare(&a, &b, options);
        object(&report, 10)["position"]["mean"].as_f64().unwrap()
    };
    assert!(mean(&["--offset", "1536"]) > mean(&[]));

    // one that is there, and small beside what it leaves
    let a = dir.set("a", &to_and_fro(&[(0, 1.0)], 0, 0.0));
    let b = dir.set("b", &to_and_fro(&[(100, 1.0)], 0, -0.4));
    let shift = &dir.compare(&a, &b, &[])["shift"];
    assert_eq!(
        (&shift["reason"], &shift["samples"]),
        (&json!("none_fits"), &json!(100))
    );
    let b = dir.set("b", &to_and_fro(&[(100, 1.0)], 0, 0.0));
    let shift = &dir.compare(&a, &b, &[])["shift"];
    assert_eq!(
        (&shift["found"], &shift["samples"]),
        (&json!(true), &json!(100))
    );
}

/// Gains that are alike in dB are alike, though their factors are not.
#[test]
fn r21_p6_sides_that_are_equal_have_no_better_mapping() {
    let dir = Dir::new();
    let set = |name: &str, gains: [&str; 2]| {
        let mut scene = alone();
        scene.objects.push(11);
        for (id, gain) in [10, 11].into_iter().zip(gains) {
            let fields = format!("pos: [0, 0, 0]; active: true; gain: {gain}; rampLength: 0");
            scene = scene.with(id, 0, &fields).with(id, 5000, "active: true");
        }
        dir.set(name, &scene)
    };
    let report = dir.compare(&set("a", ["15", "15.04"]), &set("b", ["15.04", "15"]), &[]);
    assert_eq!(report["verdict"], "equal");
    assert_eq!(report["better_map"], Value::Null);
}

#[test]
fn r21_p6_an_offset_that_is_the_whole_shift_is_said_to_be() {
    let dir = Dir::new();
    let a = dir.set("a", &Scene::new());
    let said = dir.text(&a, &a, &["--offset", "1000"], 7);
    assert!(said.contains("Shift:    none without --offset ("), "{said}");
    assert!(!said.contains(" 0 samples"), "{said}");
}

/// More objects than can be held to each other in a run are compared as they
/// are, and it is said that no other mapping was looked for.
#[test]
fn r21_p6_too_many_objects_to_look_for_a_mapping() {
    let dir = Dir::new();
    let set = |name: &str, count: u32, x: f64| {
        let mut scene = alone();
        scene.objects = (10..10 + count).collect();
        for id in scene.objects.clone() {
            scene = scene.with(id, 0, &format!("pos: [{x}, 0, 0]; {START}"));
        }
        dir.set(name, &scene.with(10, 9000, "gain: 0"))
    };
    let (a, b) = (set("a", 1500, 0.0), set("b", 1500, 0.5));
    let report = dir.compare(&a, &b, &[]);
    assert_eq!(report["map_sought"], false);
    let said = dir.text(&a, &b, &[], 7);
    assert!(said.contains("Mapping:  not looked at: "), "{said}");
    let (a, b) = (set("a", 40, 0.0), set("b", 40, 0.5));
    assert_eq!(dir.compare(&a, &b, &[])["map_sought"], true);
}

/// Without audio the time compared goes to the end of the last ramp, also
/// where the last event leaves its `rampLength` to one before it.
#[test]
fn r21_p6_the_last_ramp_is_compared_to_its_end() {
    let dir = Dir::new();
    let place = "pos: [0, 0, 0]; active: true; gain: 0; size: 0; rampLength: 10000";
    let still = dir.set("still", &alone().with(10, 0, place));
    let last = |name: &str, fields: &str| {
        dir.set(name, &alone().with(10, 0, place).with(10, 20_000, fields))
    };
    let far = last("far", "pos: [1, 1, 1]; size: 1");
    let other = last("other", "pos: [-1, -1, -1]; gain: -inf; size: 0");
    for (a, b, kinds, most) in [
        (&far, &other, &["position", "gain", "size"][..], 2.0),
        (&far, &still, &["position", "size"], 1.0),
        (&still, &far, &["position", "size"], 1.0),
    ] {
        let report = dir.compare(a, b, &[]);
        assert_eq!(differences(&report), kinds);
        assert_eq!(report["compared"]["samples"], 30_001);
        let position = &object(&report, 10)["position"];
        assert_eq!(
            (&position["largest"], &position["sample"]),
            (&json!(most), &json!(30_000))
        );
        let report = dir.compare(a, b, &["--offset", "-500"]);
        assert_eq!(report["verdict"], "different");
    }
    // a ramp that another event cuts short does not go on
    let cut = last("cut", "gain: 0; rampLength: 5");
    let report = dir.compare(&cut, &cut, &[]);
    assert_eq!(report["compared"]["samples"], 20_006);

    let bed = |name: &str, scene: Scene| {
        let scene = scene.with(3, 0, "gain: 0; rampLength: 48000");
        dir.set(name, &scene.with(10, 0, place))
    };
    let a = bed("a", alone().with(3, 100_000, "gain: -60"));
    let report = dir.compare(&a, &bed("b", alone()), &[]);
    assert_eq!(differences(&report), ["gain"]);
}

/// A set without its audio that goes on where the other side has ended is
/// longer: that much is known, and what it does there is not compared.
#[test]
fn r21_p6_events_past_the_end_of_the_other_side_are_a_length() {
    let dir = Dir::new();
    let place = format!("pos: [0, 0, 0]; {START}");
    let a = dir.set("a", &alone().with(10, 0, &place));
    silence(&a, 2, 5000);
    for (at, options, kinds) in [
        (4999, &[][..], &[][..]),
        (5000, &[], &["length"]),
        (5000, &["1"], &[]),
        (5001, &["1"], &["length"]),
    ] {
        let last = alone()
            .with(10, 0, &place)
            .with(10, at, "pos: [1, 0, 0]; rampLength: 9");
        let b = dir.set("b", &last);
        for (one, other, sign) in [(&a, &b, ""), (&b, &a, "-")] {
            let offset: Vec<_> = options
                .iter()
                .map(|by| format!("--offset={sign}{by}"))
                .collect();
            let offset: Vec<_> = offset.iter().map(String::as_str).collect();
            let report = dir.compare(one, other, &offset);
            assert_eq!(differences(&report), kinds, "{at} {offset:?}");
            if !kinds.is_empty() {
                let said = dir.text(one, other, &offset, 7);
                assert!(
                    said.contains(&format!("events up to sample {at}")),
                    "{said}"
                );
            }
        }
    }
}

/// An element has arrived once it has stayed where its ramp ended: one that
/// goes on at once was never there, and no share is over the whole.
#[test]
fn r21_p6_an_arrival_stays_from_the_end_of_its_ramp() {
    let dir = Dir::new();
    let passing = |name: &str, late: u64, on: u64, places: [&str; 2]| {
        let mut scene = alone().with(10, 0, &format!("pos: [-1, -1, 0]; {START}"));
        let mut at = 10_000 + late;
        for k in 0..10 {
            for (after, place, ramp) in [
                (0, places[0], 5000),
                (5000 + on, places[1], 0),
                (8000 + on, "[-1, -1, 0]", 0),
            ] {
                scene = scene.with(10, at + after, &format!("pos: {place}; rampLength: {ramp}"));
            }
            at += 19_000 + (k * k * 1777) % 9001;
        }
        dir.set(name, &scene.with(10, at + 30_000, "gain: 0"))
    };
    let near = [
        ["[0, 0, 0]", "[0.06, 0, 0]"],
        ["[0.03, 0.03, 0]", "[0.03, -0.03, 0]"],
    ];
    let (a, b) = (passing("a", 0, 0, near[0]), passing("b", 1536, 0, near[1]));
    let shift = &dir.compare(&a, &b, &[])["shift"];
    assert!(shift["matched_share"].as_f64().unwrap() <= 1.0, "{shift}");
    assert!(shift["matched"].as_u64().unwrap() <= 30, "{shift}");
    // three places in every round, two where the first is left too soon
    let far = ["[0, 0, 0]", "[1, 0, 0]"];
    for (on, arrivals) in [(2047, 20), (2048, 30)] {
        let (a, b) = (passing("a", 0, on, far), passing("b", 1536, on, far));
        let shift = &dir.compare(&a, &b, &[])["shift"];
        assert_eq!(
            (&shift["samples"], &shift["matched"]),
            (&json!(1536), &json!(arrivals)),
            "{shift}"
        );
    }
}

/// The path of an encoder that smooths motion, on time, and the same moved by
/// a real shift.
const SENT: [(u64, f64); 4] = [(0, 0.726), (1536, 0.919), (3072, 0.984), (4608, 1.0)];
const SMOOTHED: [(u64, f64); 5] = [
    (0, 0.516),
    (1536, 0.806),
    (3072, 0.935),
    (4608, 0.984),
    (6144, 1.0),
];

/// A shift leaves out the start of one side and the end of the other. What
/// differs there alone is no reason to believe it.
#[test]
fn r21_p6_a_shift_is_not_known_by_what_it_leaves_out() {
    let dir = Dir::new();
    const BED: [&str; 10] = [
        "L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Lts", "Rts",
    ];
    // each half of the bed is silent for so long at the start and at the end
    let set = |name: &str, path: &[(u64, f64)], start: [u64; 2], end: [u64; 2]| {
        let mut scene = to_and_fro(path, 1536, 0.0);
        let last = scene.events.iter().map(|e| e.1).max().unwrap();
        scene.bed = (0..).zip(BED).collect();
        for id in 0..10 {
            let half = usize::from(id >= 5);
            let mut gain = |at: u64, db: &str| {
                let fields = format!("gain: {db}; rampLength: 0");
                scene.events.push((id, at, fields));
            };
            if start[half] > 0 {
                gain(0, "-inf");
            }
            gain(start[half], "0");
            if end[half] > 0 {
                gain(last - end[half], "-inf");
            }
        }
        let atmos = dir.set(name, &scene);
        silence(&atmos, 11, last as usize);
        atmos
    };
    let (none, all, slow) = ([0; 2], [1536; 2], [1536, 3072]);
    for (end, start) in [
        (none, all),
        (all, none),
        (all, all),
        (none, slow),
        (slow, none),
    ] {
        let a = set("a", &SENT, none, end);
        let b = set("b", &SMOOTHED, start, none);
        for (one, other, by) in [(&a, &b, 1536), (&b, &a, -1536)] {
            let shift = &dir.compare(one, other, &[])["shift"];
            assert_eq!(
                (&shift["reason"], &shift["samples"]),
                (&json!("none_fits"), &json!(by)),
                "{end:?} {start:?}: {shift}"
            );
        }
    }
}

/// Whether there is a shift does not hang on the `--offset` of the run.
#[test]
fn r21_p6_a_shift_is_the_same_at_every_offset() {
    let dir = Dir::new();
    let of = |by: u64, gain: f64| {
        let name = format!("s{by}{gain}");
        dir.set(&name, &to_and_fro(&[(by, 1.0)], 0, gain))
    };
    let a = of(0, 0.0);
    for (b, found, samples) in [
        (of(0, -0.4), true, 0),
        (of(100, 0.0), true, 100),
        (of(100, -0.4), false, 100),
    ] {
        for offset in ["0", "100", "-100", "37"] {
            let report = dir.compare(&a, &b, &["--offset", offset]);
            let shift = &report["shift"];
            assert_eq!(
                (&shift["found"], &shift["samples"], &shift["matched"]),
                (&json!(found), &json!(samples), &json!(15)),
                "{offset}: {shift}"
            );
            let code = report["exit_code"].as_i64().unwrap() as i32;
            let said = dir.text(&a, &b, &["--offset", offset], code);
            assert!(!said.contains("+0 samples"), "{said}");
        }
    }
    // where nothing fits, and none is best
    let mut torn = Scene::new();
    let a = dir.set("a", &torn);
    for event in torn.events.iter_mut().filter(|e| e.1 > 0 && e.0 != 10) {
        event.1 += 700 * u64::from(event.0 - 10);
    }
    let b = dir.set("b", &torn);
    for offset in ["0", "100", "700", "1400"] {
        let report = dir.compare(&a, &b, &["--offset", offset]);
        assert_eq!(report["shift"]["reason"], "none_fits", "{report}");
        assert_eq!(report["shift"]["samples"], 0, "of three alike the least");
        let said = dir.text(&a, &b, &["--offset", offset], 7);
        assert!(said.contains("no shift at all brings"), "{said}");
        assert!(!said.contains("+0 samples"), "{said}");
    }
}

/// Several shifts that fit are said to be several: the text names none.
#[test]
fn r21_p6_one_of_several_shifts_is_not_named() {
    let dir = Dir::new();
    let to_and_fro = |name: &str, late: u64| {
        let mut scene = alone().with(10, 0, &format!("pos: [-1, 0, 0]; {START}"));
        for k in 1..60 {
            let x = if k % 2 == 0 { -1 } else { 1 };
            scene = scene.with(10, 8000 * k + late, &format!("pos: [{x}, 0, 0]"));
        }
        dir.set(name, &scene)
    };
    let (a, b) = (to_and_fro("a", 0), to_and_fro("b", 1000));
    assert_eq!(dir.compare(&a, &b, &[])["shift"]["samples"], 1000);
    let said = dir.text(&a, &b, &[], 7);
    let line = said
        .lines()
        .find(|line| line.starts_with("Shift:"))
        .unwrap();
    assert!(line.contains("several shifts fit"), "{line}");
    assert!(!line.contains(|c: char| c.is_ascii_digit()), "{line}");
}

/// What `master-check` takes for a rate is one here, and it is not named for
/// a limit that it does not know.
#[test]
fn r21_p6_a_refusal_names_master_check_where_it_has_the_fault() {
    let dir = Dir::new();
    let set = |from: &str, to: &str| {
        let scene = alone().with(10, 0, &format!("pos: [0, 0, 0]; {START}"));
        let atmos = dir.set("m", &scene.with(10, 7, "gain: -3"));
        change(&atmos, from, to);
        atmos
    };
    for rate in ["48000.0", "4.8e4", "\"48000\""] {
        let atmos = set("sampleRate: 48000", &format!("sampleRate: {rate}"));
        assert_eq!(dir.oadec(&["master-check", &atmos]).status.code(), Some(0));
        let report = dir.compare(&atmos, &atmos, &[]);
        assert_eq!(report["sample_rate"], 48_000);
    }
    let last = "samplePos: 281474976710655";
    for (from, to, named) in [
        ("sampleRate: 48000", "sampleRate: 192001", false),
        ("sampleRate: 48000", "sampleRate: 4294967296", true),
        ("sampleRate: 48000", "sampleRate: 48000.5", true),
        ("sampleRate: 48000", "sampleRate: 0", true),
        ("samplePos: 7", "samplePos: 281474976710656", false),
        ("gain: -3", "gain: 101", false),
        ("gain: -3", "pos: [0, 17, 0]", false),
        ("gain: -3", "size: -17", false),
        ("gain: -3", "rampLength: 4294967296", false),
        ("gain: -3", "gain: loud", true),
        ("gain: -3", "rampLength: 0.5", true),
        // the ramp in force, which an event before it gave
        (
            "rampLength: 0\n  - ID: 10\n    samplePos: 7",
            &format!("rampLength: 1\n  - ID: 10\n    {last}"),
            false,
        ),
    ] {
        let atmos = set(from, to);
        let checked = dir.oadec(&["master-check", &atmos]).status.code();
        assert_eq!(checked, Some(if named { 7 } else { 0 }), "{to}");
        let said = dir.text(&atmos, &atmos, &[], 2);
        assert_eq!(said.contains("master-check"), named, "{to}: {said}");
    }
    let whole = set("samplePos: 7", last);
    assert_eq!(dir.compare(&whole, &whole, &[])["verdict"], "equal");
}

/// Two values of one field at one sample are no value: the set is refused, by
/// the name `master-check` has for it, wherever in the file the two stand.
#[test]
fn r21_p6_two_values_at_one_sample_are_refused() {
    let dir = Dir::new();
    let first = "pos: [0, 0, 0]; active: true; gain: 0; size: 0; rampLength: 4";
    let scene = || alone().with(10, 0, first).with(10, 500, "pos: [1, 0, 0]");
    let clean = dir.set("clean", &scene());
    let checked = |atmos: &str| dir.oadec(&["master-check", atmos, "--json"]).stdout;
    for (at, fields, field) in [
        (0, "pos: [0, 0, 1]", "pos"),
        (0, "active: false", "active"),
        (0, "gain: -inf", "gain"),
        (0, "size: 0.5", "size"),
        (0, "rampLength: 5", "rampLength"),
        (500, "pos: [1, 0, 0.5]", "pos"),
    ] {
        // behind the last event, and between the two
        for late in [false, true] {
            let mut twice = scene().with(10, at, fields);
            if late {
                twice.events.sort_by_key(|e| e.1);
            }
            let twice = dir.set("twice", &twice);
            assert!(
                String::from_utf8(checked(&twice))
                    .unwrap()
                    .contains("event.conflict")
            );
            for (a, b) in [(&clean, &twice), (&twice, &clean), (&twice, &twice)] {
                let said = dir.text(a, b, &[], 2);
                let named = format!("event.conflict: {field} of element 10 is both ");
                assert!(said.contains(&named), "{fields}: {said}");
                assert!(said.contains(&format!("at sample {at}")), "{said}");
                assert!(said.contains("master-check"), "{said}");
            }
        }
    }
    // the same value however it is written, another field, another element
    for (id, fields) in [
        (10, "pos: [0.0, -0, 0e0]; rampLength: 4.0"),
        (10, "snap: true"),
        (3, "gain: 0; rampLength: 9"),
    ] {
        let atmos = dir.set("same", &scene().with(id, 0, fields));
        assert_eq!(
            dir.compare(&clean, &atmos, &[])["verdict"],
            "equal",
            "{fields}"
        );
    }
}

/// What `master-check` has against a set and a value does not hang on is
/// compared all the same.
#[test]
fn r21_p6_a_set_with_a_fault_that_leaves_its_values_is_compared() {
    let dir = Dir::new();
    let mut scene = alone().with(10, 9000, "gain: -3");
    scene = scene.with(10, 0, &format!("pos: [0, 0, 0]; {START}"));
    scene.bed = vec![(3, "R"), (4, "L"), (5, "Foo")];
    scene.objects.push(11);
    let atmos = dir.set("m", &scene);
    silence(&atmos, 5, 5000);
    let done = dir.oadec(&["master-check", &atmos, "--json"]);
    assert_eq!(done.status.code(), Some(7));
    assert_eq!(dir.compare(&atmos, &atmos, &[])["verdict"], "equal");
}
