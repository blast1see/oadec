//! `oadec master-check`: on the masters oadec writes, which have no error,
//! and on what an edit makes of one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use oadec_spatial::inspect::Rule;
use serde_json::Value;

#[path = "support/schema.rs"]
mod schema;

const SCHEMA: &str = include_str!("../../../docs/schemas/master-check.schema.json");
const FIXTURES: [&str; 2] = ["authored-scene.mlp", "authored-scene.ec3"];

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "oadec-master-check-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn oadec(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oadec"));
    command.args(args).output().unwrap()
}

/// Decodes a fixture to the master `out`.
fn written(fixture: &str, out: &Path, options: &[&str]) {
    let input = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
    let mut args = vec!["decode", &input, "-o", out.to_str().unwrap()];
    args.extend(options);
    let done = oadec(&args);
    assert_eq!(done.status.code(), Some(0), "{done:?}");
}

/// The report of `file`, held to the schema and to the exit code.
fn check(file: &Path) -> Value {
    let done = oadec(&["master-check", file.to_str().unwrap(), "--json"]);
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, &report, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {report}");
    assert_eq!(report["exit_code"], done.status.code().unwrap());
    report
}

fn rules(report: &Value) -> Vec<(&str, u64)> {
    let rules = report["rules"].as_array().unwrap().iter();
    rules
        .map(|r| (r["rule"].as_str().unwrap(), r["count"].as_u64().unwrap()))
        .collect()
}

/// A DAMF set oadec wrote.
struct Set(Dir);

impl Set {
    fn new() -> Self {
        let dir = Dir::new();
        written(FIXTURES[0], &dir.0.join("m"), &["--format", "damf"]);
        Self(dir)
    }

    fn header(&self) -> PathBuf {
        self.0.0.join("m.atmos")
    }

    /// Makes `from`, which stands once in the file `name`, `to`.
    fn edit(&self, name: &str, from: &str, to: &str) {
        let path = self.0.0.join(name);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(from).count(), 1, "{from}");
        fs::write(path, text.replace(from, to)).unwrap();
    }

    /// Adds events at the end of the metadata.
    fn add(&self, events: &str) {
        let path = self.0.0.join("m.atmos.metadata");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, text + events).unwrap();
    }

    fn found(&self) -> (i64, Vec<(String, u64)>) {
        let report = check(&self.header());
        let rules = rules(&report);
        (
            report["exit_code"].as_i64().unwrap(),
            rules.iter().map(|(r, n)| ((*r).to_owned(), *n)).collect(),
        )
    }
}

#[test]
fn what_oadec_writes_has_no_error() {
    for fixture in FIXTURES {
        let dir = Dir::new();
        for (out, options, warned) in [
            ("a", &["--format", "damf"][..], &[][..]),
            (
                "b",
                &["--format", "damf", "--no-bed-conform"],
                &["bed.not_712"],
            ),
            (
                "c",
                &["--format", "damf", "--metadata-only"],
                &["audio.absent"],
            ),
            (
                "d",
                &["--format", "damf", "--metadata-only", "--no-bed-conform"],
                &["bed.not_712", "audio.absent"],
            ),
            ("e", &["--format", "adm"], &[]),
            (
                "f",
                &["--format", "adm", "--no-bed-conform"],
                &["bed.not_712"],
            ),
        ] {
            let mut file = dir.0.join(out);
            written(fixture, &file, options);
            let adm = options.contains(&"adm");
            file.set_extension(if adm { "wav" } else { "atmos" });
            let report = check(&file);
            let names: Vec<_> = rules(&report).iter().map(|(r, _)| *r).collect();
            assert_eq!(names, warned, "{fixture} {options:?}: {report}");
            assert_eq!(report["errors"], 0);
            assert_eq!(report["verdict"], "clean");
        }
    }
}

/// The edits that were put to an encoder: which it refused, which it took and
/// coded to another place, and which changed nothing.
#[test]
fn the_edits_an_encoder_was_given_are_classed() {
    let intact = Set::new();
    assert_eq!(intact.found(), (0, vec![]));

    // the events of an object left out: taken, and the sound moved
    let set = Set::new();
    let path = set.0.0.join("m.atmos.metadata");
    let text = fs::read_to_string(&path).unwrap();
    let mut events: Vec<_> = text.split("  - ID: ").collect();
    events.retain(|event| !event.starts_with("11\n"));
    fs::write(&path, events.join("  - ID: ")).unwrap();
    assert_eq!(set.found(), (7, vec![("object.no_position".into(), 1)]));

    // two positions at one sample: taken, and the last one counted
    let event =
        |sample: u32, pos: &str| format!("  - ID: 20\n    samplePos: {sample}\n    pos: {pos}\n");
    let set = Set::new();
    set.add(&(event(95_500, "[1, 1, 0]") + &event(95_500, "[1, -1, 0]")));
    assert_eq!(set.found(), (7, vec![("event.conflict".into(), 1)]));

    // an event past the end: taken, and never played
    let set = Set::new();
    set.add(&event(96_000, "[1, 1, 0]"));
    assert_eq!(set.found(), (7, vec![("event.beyond_end".into(), 1)]));

    // events out of order that agree: the same bytes
    let set = Set::new();
    set.add(&(event(95_800, "[1, 1, 0]") + &event(95_500, "[1, -1, 0]")));
    assert_eq!(set.found(), (0, vec![("event.order".into(), 1)]));

    // another rate of the metadata: refused
    let set = Set::new();
    set.edit("m.atmos.metadata", "sampleRate: 48000", "sampleRate: 96000");
    assert_eq!(set.found(), (7, vec![("rate.mismatch".into(), 1)]));

    // float samples: refused
    let set = Set::new();
    let path = set.0.0.join("m.atmos.audio");
    let mut audio = fs::read(&path).unwrap();
    assert_eq!(&audio[8..12], b"desc");
    audio[35] |= 1; // the flag of floating point
    fs::write(&path, audio).unwrap();
    assert_eq!(set.found(), (7, vec![("audio.format".into(), 1)]));

    // another frame rate of the list: only the project knows which is right
    let set = Set::new();
    set.edit("m.atmos", "fps: 24", "fps: 25");
    let report = check(&set.header());
    assert_eq!(rules(&report), []);
    assert_eq!(report["master"]["fps"], "25");
    let unknowable = report["unknowable"].as_array().unwrap().iter();
    let names: Vec<_> = unknowable.map(|u| u["id"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["columns.exchanged", "values.intended", "fps.project"]
    );

    // an ID the header does not have: refused, with a short file left behind
    let set = Set::new();
    set.add(&event(95_000, "[1, 1, 0]").replace("20", "21"));
    assert_eq!(set.found(), (7, vec![("event.unknown_id".into(), 1)]));

    // two columns exchanged: taken, every position wrong, and nothing here
    // can show it
    let set = Set::new();
    let path = set.0.0.join("m.atmos.audio");
    let mut audio = fs::read(&path).unwrap();
    let start = audio.windows(4).position(|w| w == b"data").unwrap() + 16;
    for frame in audio[start..].as_chunks_mut::<{ 21 * 3 }>().0 {
        let (left, right) = frame.split_at_mut(11 * 3);
        left[10 * 3..].swap_with_slice(&mut right[..3]);
    }
    assert_ne!(audio, fs::read(&path).unwrap());
    fs::write(&path, audio).unwrap();
    assert_eq!(set.found(), (0, vec![]));
}

/// A file 0.22.0 wrote has ends of blocks that are 10 us off, a later one can
/// have none: neither is a fault.
#[test]
fn the_ends_of_blocks_of_either_writer_are_sound() {
    let dir = Dir::new();
    written(FIXTURES[0], &dir.0.join("m"), &["--format", "adm"]);
    let bytes = fs::read(dir.0.join("m.wav")).unwrap();
    let start = bytes.windows(4).position(|w| w == b"axml").unwrap() + 8;
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    // the first block of several of an object, its duration a unit off or two
    let block = text
        .match_indices("rtime=\"00:00:00.00000\" duration=\"")
        .map(|(at, found)| at + found.len())
        .find(|at| !text[*at..].starts_with("00:00:02.00000"))
        .unwrap();
    let units = |n: i64| {
        let last = start + block + 9;
        let digits = std::str::from_utf8(&bytes[last..last + 5]).unwrap();
        let mut edited = bytes.clone();
        let value = digits.parse::<i64>().unwrap() + n;
        edited[last..last + 5].copy_from_slice(format!("{value:05}").as_bytes());
        let path = dir.0.join("edited.wav");
        fs::write(&path, edited).unwrap();
        let report = check(&path);
        let master = &report["master"]["rounded_ends"];
        (
            report["exit_code"].as_i64().unwrap(),
            master.as_i64().unwrap(),
            rules(&report)
                .iter()
                .map(|(r, _)| (*r).to_owned())
                .collect::<Vec<_>>(),
        )
    };
    let (code, rounded, found) = units(0);
    assert_eq!((code, found.len()), (0, 0));
    for n in [-1, 1] {
        assert_eq!(units(n), (0, rounded + 1, vec![]), "{n}");
    }
    assert_eq!(units(-3), (0, rounded, vec!["adm.gap".into()]));
    assert_eq!(units(3), (7, rounded, vec!["adm.overlap".into()]));
}

#[test]
fn the_text_says_the_findings_and_the_verdict() {
    let set = Set::new();
    let events: String = (0..25)
        .map(|n| format!("  - ID: 99\n    samplePos: {n}\n"))
        .collect();
    set.add(&events);
    set.edit("m.atmos", "fps: 24", "fps: 26");
    let done = oadec(&["master-check", set.header().to_str().unwrap()]);
    assert_eq!(done.status.code(), Some(7));
    let text = String::from_utf8(done.stdout).unwrap();
    for line in [
        "Audio:      21 columns, 48000 Hz, 96000 samples (2.000 s)",
        "Programme:  bed L R C LFE Lss Rss Lrs Rrs Lts Rts, 11 objects, 61 events",
        "error       event.unknown_id: 5 more, not listed",
        "Verdict:    non-conformant (25 errors, 1 warnings)",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }
    let warning = text.find("warning     fps.unlisted").unwrap();
    let error = text.find("error       event.unknown_id").unwrap();
    assert!(error < warning, "errors come first");
    assert!(text.contains("Not seen:   audio columns of equal number"));
}

#[test]
fn what_is_no_master_exits_2_and_is_not_changed() {
    let dir = Dir::new();
    let junk = dir.0.join("junk");
    fs::write(&junk, "junk").unwrap();
    for (file, says) in [
        (junk.as_path(), "neither an ADM BWF file"),
        (&dir.0.join("none"), "opening"),
        (&dir.0, "not a regular file"),
        (Path::new("-"), "not from standard input"),
    ] {
        let done = oadec(&["master-check", file.to_str().unwrap()]);
        assert_eq!(done.status.code(), Some(2), "{file:?}");
        assert!(done.stdout.is_empty());
        let err = String::from_utf8(done.stderr).unwrap();
        assert!(err.contains(says), "{err}");
        let done = oadec(&["master-check", file.to_str().unwrap(), "--json"]);
        let document: Value = serde_json::from_slice(&done.stdout).unwrap();
        assert_eq!(document["verdict"], "failed");
        assert_eq!(document["exit_code"], 2);
        assert!(document["error"].as_str().unwrap().contains(says));
    }
    assert_eq!(fs::read(&junk).unwrap(), b"junk");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn the_schema_and_the_document_name_every_rule() {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let names = schema["$defs"]["rule"]["enum"].as_array().unwrap();
    let names: Vec<_> = names.iter().map(|n| n.as_str().unwrap()).collect();
    let rules: Vec<_> = Rule::ALL.iter().map(|r| r.id()).collect();
    assert_eq!(names, rules);
    let text = include_str!("../../../docs/master-check.md");
    let table: Vec<_> = text
        .lines()
        .filter_map(|l| l.strip_prefix("| `")?.split_once("` | "))
        .filter(|(_, rest)| rest.starts_with("error") || rest.starts_with("warning"))
        .map(|(id, rest)| (id, rest.split(' ').next().unwrap()))
        .collect();
    let known: Vec<_> = Rule::ALL
        .iter()
        .map(|r| (r.id(), r.class().name()))
        .collect();
    assert_eq!(table, known);
}
