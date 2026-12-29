//! `delivery`, the field of a report that says what became of the output:
//! every kind of output at every exit code, the same in `--json`,
//! `--report`, `--events` and from a pipe, held to the schemas.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

#[path = "support/hrir.rs"]
#[allow(dead_code, reason = "shared with the tests of the render")]
mod hrir;
#[path = "support/isf.rs"]
mod isf;
#[path = "support/programmes.rs"]
mod programmes;
#[path = "support/schema.rs"]
mod schema;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("oadec-delivery-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn at(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn input(&self, bytes: &[u8]) -> String {
        let input = self.at("input.bin");
        fs::write(&input, bytes).unwrap();
        input
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(args: &[&str], stdin: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(bytes) = stdin {
        // a run that refuses its options reads nothing
        let _ = child.stdin.take().unwrap().write_all(bytes);
    }
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn check_schema(document: &str, value: &Value) {
    let root: Value = serde_json::from_str(document).unwrap();
    let mut errors = Vec::new();
    schema::validate(&root, &root, value, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {value}");
}

const REPORT: &str = include_str!("../../../docs/schemas/decode-report.schema.json");
const EVENTS: &str = include_str!("../../../docs/schemas/events.schema.json");

/// The one document `bytes` hold, and nothing after it.
fn document(bytes: &[u8]) -> Value {
    let value = serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{e}: {}", text(bytes)));
    check_schema(REPORT, &value);
    value
}

/// The `delivery` of the record that ends a log.
fn finished(log: &str) -> Value {
    let log = fs::read_to_string(log).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for row in &rows {
        check_schema(EVENTS, row);
    }
    let last = rows.last().unwrap();
    assert_eq!(last["type"], "finish", "{log}");
    last["delivery"].clone()
}

/// `delivery` with its files named as they are in `dir`.
fn named(delivery: &Value, dir: &Dir) -> Value {
    let mut delivery = delivery.clone();
    for file in delivery["files"].as_array_mut().unwrap() {
        for key in ["asked", "path"] {
            let path = Path::new(file[key].as_str().unwrap()).to_path_buf();
            let name = path.strip_prefix(&dir.0).unwrap_or(&path);
            assert!(
                file[key] == "-" || path.exists() || key == "asked",
                "{file}: no such file"
            );
            file[key] = json!(name.to_str().unwrap());
        }
    }
    delivery
}

fn fixture(name: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::read(root.join("tests/fixtures").join(name))
        .or_else(|_| fs::read(root.join("../oadec-eac3/tests/fixtures").join(name)))
        .unwrap()
}

/// `stream` with a byte changed two thirds into it.
fn damaged(mut stream: Vec<u8>) -> Vec<u8> {
    let at = stream.len() * 2 / 3;
    stream[at] ^= 0x55;
    stream
}

/// The TrueHD `stream` with the directory of a unit two thirds into it broken,
/// which a decode told to stop at damage cannot pass.
fn broken(mut stream: Vec<u8>) -> Vec<u8> {
    let mut at = 0;
    while at < stream.len() * 2 / 3 {
        at += usize::from(u16::from_be_bytes([stream[at], stream[at + 1]]) & 0xfff) * 2;
    }
    stream[at + 4] ^= 0x55;
    stream
}

/// `stream` ending inside its last unit.
fn cut(mut stream: Vec<u8>) -> Vec<u8> {
    stream.truncate(stream.len() - 9);
    stream
}

/// The access units of the TrueHD `stream`, and which of them carry a major
/// sync.
fn units(stream: &[u8]) -> (Vec<Vec<u8>>, Vec<usize>) {
    let mut extractor = oadec_truehd::Extractor::new();
    extractor.push(stream);
    let (units, left) = extractor.finish().unwrap();
    assert_eq!(left, 0);
    let syncs = (0..units.len()).filter(|&i| units[i].has_major_sync);
    let syncs: Vec<usize> = syncs.collect();
    assert!(syncs.len() > 3);
    (units.into_iter().map(|unit| unit.bytes).collect(), syncs)
}

/// `units` in a row, those from `from` on with their input timing `by`
/// samples earlier.
fn earlier(mut units: Vec<Vec<u8>>, from: usize, by: u16) -> Vec<u8> {
    for unit in &mut units[from..] {
        let timing = u16::from_be_bytes([unit[2], unit[3]]).wrapping_sub(by);
        unit[2..4].copy_from_slice(&timing.to_be_bytes());
    }
    let mut stream = units.concat();
    oadec_truehd::repair::repair_stream(&mut stream);
    stream
}

fn isf_stream() -> Vec<u8> {
    let dir = Dir::new();
    let path = dir.0.join("isf.thd");
    isf::write_isf_stream(&path);
    fs::read(path).unwrap()
}

/// What a cell of the table comes to.
struct Cell {
    input: Vec<u8>,
    more: &'static [&'static str],
    code: i32,
    status: &'static str,
    reason: Value,
    /// The names the files have.
    files: Vec<String>,
}

/// Runs one cell every way a program can ask for it, and gives its
/// `delivery`.
fn deliver(kind: &str, args: &[&str], out: &str, cell: &Cell) -> Value {
    let case = format!("{kind}, exit {}", cell.code);
    let mut all: Vec<(&str, Value)> = Vec::new();
    for way in ["json", "report", "events", "json+events", "pipe"] {
        let dir = Dir::new();
        let input = dir.input(&cell.input);
        let output = dir.at(out);
        let (log, report) = (dir.at("log.jsonl"), dir.at("report.json"));
        let mut line = vec!["decode", &input, "-o", &output];
        line.extend(args);
        line.extend(cell.more);
        match way {
            "json" => line.push("--json"),
            "report" => line.extend(["--report", &report]),
            "events" => line.extend(["--events", &log]),
            "json+events" => line.extend(["--json", "--events", &log]),
            _ => {
                line[1] = "-";
                line.push("--json");
            }
        }
        let ran = run(&line, (way == "pipe").then_some(&cell.input[..]));
        let case = format!("{case}, {way}: {}", text(&ran.stderr));
        assert_eq!(ran.status.code(), Some(cell.code), "{case}");
        let delivery = match way {
            "events" => finished(&log),
            // a run that fails leaves the report that was there
            "report" if cell.code == 2 => {
                assert!(!Path::new(&report).exists(), "{case}");
                continue;
            }
            "report" => document(&fs::read(&report).unwrap())["delivery"].clone(),
            _ => {
                let said = document(&ran.stdout);
                let code = said.get("exit_code").or(said.get("combined_exit_code"));
                assert_eq!(code, Some(&json!(cell.code)), "{case}");
                if way == "json+events" {
                    assert_eq!(said["delivery"], finished(&log), "{case}");
                }
                said["delivery"].clone()
            }
        };
        let delivery = named(&delivery, &dir);
        assert_eq!(delivery["status"], cell.status, "{case}{delivery}");
        assert_eq!(delivery["reason"], cell.reason, "{case}{delivery}");
        let files: Vec<&str> = delivery["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(files, cell.files, "{case}{delivery}");
        all.push((way, delivery));
    }
    let (_, first) = &all[0];
    for (way, other) in &all {
        assert_eq!(other, first, "{case}: {way}");
    }
    first.clone()
}

/// A kind of output: its arguments, its name, a stream for it, and the names
/// of its files where it is whole and where it is partial.
struct Kind {
    name: &'static str,
    args: &'static [&'static str],
    out: &'static str,
    stream: Vec<u8>,
    whole: &'static [&'static str],
    partial: &'static [&'static str],
}

fn kinds() -> Vec<Kind> {
    let programmes = programmes::interleaved(&[
        programmes::Lane::from_start(programmes::programme("eac3-20-coupled.ec3", 0)),
        programmes::Lane::from_start(programmes::programme("eac3-20-coupled.ec3", 1)),
    ]);
    vec![
        Kind {
            name: "wav",
            args: &[],
            out: "o.wav",
            stream: fixture("truehd-20-44k.thd"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
        Kind {
            name: "wav of E-AC-3",
            args: &[],
            out: "o.wav",
            stream: fixture("eac3-20-coupled.ec3"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
        Kind {
            name: "pcm",
            args: &["--format", "pcm"],
            out: "o.pcm",
            stream: fixture("truehd-20-44k.thd"),
            whole: &["o.pcm"],
            partial: &["o.partial.pcm"],
        },
        Kind {
            name: "caf",
            args: &["--format", "caf"],
            out: "o.caf",
            stream: fixture("eac3-20-coupled.ec3"),
            whole: &["o.caf"],
            partial: &["o.partial.caf"],
        },
        Kind {
            name: "w64",
            args: &["--format", "w64"],
            out: "o.w64",
            stream: fixture("truehd-20-44k.thd"),
            whole: &["o.w64"],
            partial: &["o.partial.w64"],
        },
        Kind {
            name: "split mono",
            args: &["--split-mono"],
            out: "o.wav",
            stream: fixture("truehd-20-44k.thd"),
            whole: &["o.L.wav", "o.R.wav"],
            partial: &["o.L.partial.wav", "o.R.partial.wav"],
        },
        Kind {
            name: "every presentation",
            args: &["-p", "all"],
            out: "o.wav",
            stream: fixture("truehd-20-44k.thd"),
            whole: &["o.p0.wav"],
            partial: &["o.p0.partial.wav"],
        },
        Kind {
            name: "every programme",
            args: &["--programme", "all"],
            out: "o.wav",
            stream: programmes,
            whole: &["o.g0.wav", "o.g1.wav"],
            partial: &["o.g0.partial.wav", "o.g1.partial.wav"],
        },
        Kind {
            name: "render",
            args: &["--render", "7.1.4"],
            out: "o.wav",
            stream: fixture("authored-scene.mlp"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
        Kind {
            name: "render of JOC",
            args: &["--render", "7.1.4"],
            out: "o.wav",
            stream: fixture("authored-scene.ec3"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
        Kind {
            name: "damf",
            args: &["--format", "damf"],
            out: "o",
            stream: fixture("authored-scene.mlp"),
            whole: &["o.atmos", "o.atmos.metadata", "o.atmos.audio"],
            partial: &[
                "o.partial.atmos",
                "o.partial.atmos.metadata",
                "o.partial.atmos.audio",
            ],
        },
        Kind {
            name: "damf of JOC",
            args: &["--format", "damf"],
            out: "o",
            stream: fixture("authored-scene.ec3"),
            whole: &["o.atmos", "o.atmos.metadata", "o.atmos.audio"],
            partial: &[
                "o.partial.atmos",
                "o.partial.atmos.metadata",
                "o.partial.atmos.audio",
            ],
        },
        Kind {
            name: "damf metadata",
            args: &["--format", "damf", "--metadata-only"],
            out: "o",
            stream: fixture("authored-scene.mlp"),
            whole: &["o.atmos", "o.atmos.metadata"],
            partial: &["o.partial.atmos", "o.partial.atmos.metadata"],
        },
        Kind {
            name: "adm",
            args: &["--format", "adm"],
            out: "o",
            stream: fixture("authored-scene.mlp"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
        Kind {
            name: "adm of JOC",
            args: &["--format", "adm"],
            out: "o",
            stream: fixture("authored-scene.ec3"),
            whole: &["o.wav"],
            partial: &["o.partial.wav"],
        },
    ]
}

fn names(files: &[&str]) -> Vec<String> {
    files.iter().map(ToString::to_string).collect()
}

/// Exit 0, 7 with the output at full length, 7 with a part of it, and 2, of
/// every kind of output.
#[test]
fn r19_p4_every_output_says_its_state_at_every_exit_code() {
    std::thread::scope(|scope| {
        for kind in kinds() {
            scope.spawn(move || {
                let cell = |input, code, status, reason, files: &[&str]| Cell {
                    input,
                    more: &[],
                    code,
                    status,
                    reason,
                    files: names(files),
                };
                let deliver = |cell: Cell| deliver(kind.name, kind.args, kind.out, &cell);
                let clean = |stream: &Vec<u8>| stream.clone();
                let whole = deliver(cell(
                    clean(&kind.stream),
                    0,
                    "complete",
                    Value::Null,
                    kind.whole,
                ));
                let samples = whole["length"]["samples"].as_u64().unwrap();
                assert!(samples > 0, "{}: {whole}", kind.name);
                assert_eq!(whole["length"]["exact"], true, "{}: {whole}", kind.name);

                let hurt = deliver(cell(
                    damaged(clean(&kind.stream)),
                    7,
                    "damaged",
                    Value::Null,
                    kind.whole,
                ));
                assert_eq!(hurt["length"]["samples"], samples, "{}: {hurt}", kind.name);

                let part = deliver(cell(
                    cut(clean(&kind.stream)),
                    7,
                    "partial",
                    json!("input_cut"),
                    kind.partial,
                ));
                assert_eq!(part["length"]["exact"], false, "{}: {part}", kind.name);
                // of several members the length is that of the longest
                let left = part["length"]["samples"].as_u64().unwrap();
                let one = kind.whole.len() == 1 || kind.args != ["--programme", "all"];
                assert!(if one { left < samples } else { left <= samples }, "{part}");

                let none = deliver(cell(vec![0; 5000], 2, "failed", Value::Null, &[]));
                assert_eq!(none["length"]["samples"], 0);
                assert_eq!(none["length"]["exact"], false);
            });
        }
    });
}

/// An output is as long as the programme only where nothing says otherwise:
/// units left out before a branch, bytes that are no units at the start, in
/// the middle and at the end, alone and beside a gap that was filled.
#[test]
fn r19_p4_a_length_in_doubt_is_not_exact() {
    let scene = fixture("authored-scene.mlp");
    let (whole, syncs) = units(&scene);
    let garbage = || vec![[0xde, 0xad, 0xbe, 0xef].repeat(100)];
    let (second, last) = (syncs[1], *syncs.last().unwrap());
    // four units short of the second major sync
    let branch = [&whole[..second - 4], &whole[second..]].concat();
    let late = [garbage(), whole[second..].to_vec()].concat();
    let early = [whole[..last].to_vec(), garbage()].concat();
    // a unit whose header does not read is passed over to the next major sync
    let gap = |mut units: Vec<Vec<u8>>, at: usize| {
        units[at][0] ^= 0x10;
        units.concat()
    };
    let concealed = |at: usize| {
        let mut units = whole.clone();
        units[at][4] ^= 0x55;
        units.concat()
    };
    // in the middle of a frame, whose header still reads
    let mut frames = fixture("authored-scene.ec3");
    let middle = frames.len() / 2;
    frames[middle] ^= 0x55;
    // the last unit of these is shorter than the silence for it, and another
    // stream goes on after it: one of the same shape, and one of another
    let ends = |stream: &str, next: &str| {
        let (mut units, _) = units(&fixture(stream));
        units.last_mut().unwrap()[4] ^= 0x55;
        [units.concat(), fixture(next)].concat()
    };
    // what is known to have its length
    let known = &["a concealed unit", "a damaged frame"][..];
    std::thread::scope(|scope| {
        for (name, stream) in [
            ("a branch", earlier(branch, second - 4, 160)),
            ("a late start", late.concat()),
            ("no end", early.concat()),
            ("a gap", gap(whole.clone(), syncs[2] + 3)),
            (
                "a late start and a gap",
                gap(late, 1 + syncs[2] - second + 3),
            ),
            ("a gap and no end", gap(early, syncs[2] + 3)),
            ("a concealed unit", concealed(second + 3)),
            ("a concealed end", concealed(whole.len() - 1)),
            ("a damaged frame", frames),
            (
                "a concealed end of a part",
                ends("truehd-20-44k.thd", "authored-scene.mlp"),
            ),
            (
                "a concealed end before the same",
                ends("truehd-20-44k.thd", "truehd-20-44k.thd"),
            ),
        ] {
            scope.spawn(move || {
                for args in [
                    &[][..],
                    &["--format", "damf"],
                    &["--format", "damf", "--metadata-only"],
                    &["--format", "adm"],
                    &["--render", "7.1.4"],
                ] {
                    // these have no objects to write
                    let channels = name.contains("concealed end ");
                    if channels && !args.is_empty() {
                        continue;
                    }
                    let dir = Dir::new();
                    let input = dir.input(&stream);
                    let output = dir.at("o.wav");
                    let mut line = vec!["decode", &input, "-o", &output, "--json"];
                    if channels {
                        line.extend(["--on-layout-change", "split"]);
                    }
                    let ran = run(&[&line[..], args].concat(), None);
                    let case = format!("{name} {args:?}: {}", text(&ran.stderr));
                    let metadata = args.contains(&"--metadata-only");
                    assert_eq!(ran.status.code(), Some(7), "{case}");
                    let said = document(&ran.stdout);
                    let delivery = &said["delivery"];
                    assert_eq!(delivery["status"], "damaged", "{case}{said}");
                    let exact = known.contains(&name) && (!metadata || name == "a damaged frame");
                    assert_eq!(delivery["length"]["exact"], exact, "{case}{said}");
                }
            });
        }
    });
}

/// A device takes the samples as a file does, and has no other name: what it
/// is given of a stream that ends inside a unit is partial too.
#[test]
fn r19_p4_a_cut_stream_written_to_a_device_is_partial() {
    let device = if cfg!(windows) { "NUL" } else { "/dev/null" };
    for stream in ["truehd-20-44k.thd", "eac3-20-coupled.ec3"] {
        let dir = Dir::new();
        let input = dir.input(&cut(fixture(stream)));
        let line = ["decode", &input, "-o", device, "--format", "pcm", "--json"];
        let ran = run(&line, None);
        assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
        let said = document(&ran.stdout);
        let delivery = &said["delivery"];
        assert_eq!(delivery["status"], "partial", "{said}");
        assert_eq!(delivery["reason"], "input_cut", "{said}");
        assert_eq!(delivery["length"]["exact"], false, "{said}");
        let files = json!([{"asked": device, "path": device, "partial": null}]);
        assert_eq!(delivery["files"], files, "{said}");
    }
}

/// So is that of an object output: a data stream of a file is written as it is
/// opened, and has one name.
#[cfg(windows)]
#[test]
fn r19_p4_a_cut_object_output_written_in_place_is_partial() {
    let dir = Dir::new();
    let input = dir.input(&cut(fixture("authored-scene.mlp")));
    let (asked, path) = (dir.at("host:o"), dir.at("host:o.wav"));
    fs::write(dir.at("host"), "").unwrap();
    let ran = run(
        &["decode", &input, "-o", &asked, "--format", "adm", "--json"],
        None,
    );
    assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
    let said = document(&ran.stdout);
    let delivery = &said["delivery"];
    assert_eq!(delivery["status"], "partial", "{said}");
    assert_eq!(delivery["reason"], "input_cut", "{said}");
    let files = json!([{"asked": path, "path": path, "partial": null}]);
    assert_eq!(delivery["files"], files, "{said}");
}

/// Exit 4 is of the object files alone: the loss is declared, the files are
/// whole, and the verdict says that they do not carry everything.
#[test]
fn r19_p4_a_declared_loss_is_a_complete_delivery() {
    for (args, files) in [
        (
            &["--format", "damf", "--isf", "drop"][..],
            &["o.atmos", "o.atmos.metadata", "o.atmos.audio"][..],
        ),
        (
            &["--format", "damf", "--metadata-only", "--isf", "drop"],
            &["o.atmos", "o.atmos.metadata"],
        ),
        (&["--format", "adm", "--isf", "drop"], &["o.wav"]),
    ] {
        let cell = Cell {
            input: isf_stream(),
            more: &[],
            code: 4,
            status: "complete",
            reason: Value::Null,
            files: names(files),
        };
        let delivery = deliver("a declared loss", args, "o", &cell);
        assert_eq!(delivery["length"]["exact"], true, "{delivery}");
    }
}

/// An output that ends where the stream changes, and one of a decode told to
/// stop at damage.
#[test]
fn r19_p4_an_output_that_stops_says_why() {
    let change = [fixture("truehd-20-44k.thd"), fixture("truehd-51-88k.thd")].concat();
    let alone = |dir: &Dir| {
        let input = dir.input(&fixture("truehd-20-44k.thd"));
        let ran = run(&["decode", &input, "-o", &dir.at("a.wav"), "--json"], None);
        document(&ran.stdout)["delivery"]["length"]["samples"].clone()
    };
    let first = alone(&Dir::new());
    for (args, partial) in [
        (&[][..], "o.partial.wav"),
        (&["-p", "all"], "o.p0.partial.wav"),
    ] {
        let cell = Cell {
            input: change.clone(),
            more: &[],
            code: 7,
            status: "partial",
            reason: json!("layout_change"),
            files: names(&[partial]),
        };
        let delivery = deliver("a change", args, "o.wav", &cell);
        assert_eq!(delivery["length"]["samples"], first, "{delivery}");
    }
    // both parts, one after another
    let cell = Cell {
        input: change,
        more: &["--on-layout-change", "split"],
        code: 0,
        status: "complete",
        reason: Value::Null,
        files: names(&["o.wav", "o.002.wav"]),
    };
    let both = deliver("split", &[], "o.wav", &cell);
    assert!(both["length"]["samples"].as_u64() > first.as_u64());
    let cell = Cell {
        input: broken(fixture("truehd-20-44k.thd")),
        more: &["--on-error", "stop"],
        code: 2,
        status: "partial",
        reason: json!("decode_stopped"),
        files: names(&["o.partial.wav"]),
    };
    let stopped = deliver("on error stop", &[], "o.wav", &cell);
    let samples = stopped["length"]["samples"].as_u64().unwrap();
    assert!(samples > 0 && Some(samples) < first.as_u64(), "{stopped}");
}

/// An object output that could not go on is kept as partial, every set of it,
/// and its report says so.
#[test]
fn r19_p4_an_object_output_that_could_not_go_on_is_partial() {
    let scene = fixture("authored-scene.mlp");
    let first = "o.partial.atmos o.partial.atmos.metadata o.partial.atmos.audio";
    let second = "o.002.partial.atmos o.002.partial.atmos.metadata o.002.partial.atmos.audio";
    let both = format!("{first} {second}");
    let sets = [
        scene.clone(),
        fixture("truehd-20-44k.thd"),
        broken(scene.clone()),
    ];
    let split = ["--format", "damf", "--on-layout-change", "split"];
    for (stream, args, files) in [
        (broken(scene.clone()), &["--format", "damf"][..], first),
        (broken(scene), &["--format", "adm"], "o.partial.wav"),
        (sets.concat(), &split, &both),
    ] {
        let cell = Cell {
            input: stream,
            more: &["--on-error", "stop"],
            code: 2,
            status: "partial",
            reason: json!("decode_stopped"),
            files: files.split_whitespace().map(str::to_owned).collect(),
        };
        let stopped = deliver("on error stop", args, "o", &cell);
        let length = &stopped["length"];
        assert_eq!(length["exact"], false, "{stopped}");
        let samples = length["samples"].as_u64().unwrap();
        let whole = if files == both { 96_000 } else { 0 };
        assert!(samples > whole, "{stopped}");
        assert!(samples < whole + 96_000, "{stopped}");
        let seconds = length["seconds"].as_f64().unwrap();
        assert!(
            (seconds - samples as f64 / 48_000.0).abs() < 1e-9,
            "{stopped}"
        );
    }
}

/// Standard output is a file of the delivery named `-`, and its report, on
/// standard error, is that of the decode to a file.
#[test]
fn r19_p4_standard_output_is_delivered_as_a_file_is() {
    let stereo = fixture("truehd-20-44k.thd");
    let change = [stereo.clone(), fixture("truehd-51-88k.thd")].concat();
    for (input, more, code, status, reason) in [
        (stereo.clone(), &[][..], 0, "complete", Value::Null),
        (damaged(stereo.clone()), &[], 7, "damaged", Value::Null),
        (cut(stereo.clone()), &[], 7, "partial", json!("input_cut")),
        (change.clone(), &[], 7, "partial", json!("layout_change")),
        // the output ends at the change, wherever the input does
        (cut(change), &[], 7, "partial", json!("layout_change")),
        (
            broken(stereo.clone()),
            &["--on-error", "stop"],
            2,
            "partial",
            json!("decode_stopped"),
        ),
        (vec![0; 5000], &[], 2, "failed", Value::Null),
    ] {
        for format in ["pcm", "wav"] {
            let mut lengths = Vec::new();
            for out in ["-", "file"] {
                let dir = Dir::new();
                let (file, log) = (dir.input(&input), dir.at("log.jsonl"));
                let output = if out == "-" {
                    "-".into()
                } else {
                    dir.at("o.x")
                };
                let mut line = vec!["decode", &file, "-o", &output, "--format", format];
                line.extend(["--json", "--events", &log]);
                line.extend(more);
                let ran = run(&line, None);
                let case = format!("{status} {format} {out}: {}", text(&ran.stderr));
                assert_eq!(ran.status.code(), Some(code), "{case}");
                let delivery = if out == "-" {
                    let last = text(&ran.stderr);
                    let last = last.lines().rfind(|line| line.starts_with('{')).unwrap();
                    document(last.as_bytes())["delivery"].clone()
                } else {
                    document(&ran.stdout)["delivery"].clone()
                };
                assert_eq!(delivery, finished(&log), "{case}");
                assert_eq!(delivery["status"], status, "{case}");
                assert_eq!(delivery["reason"], reason, "{case}");
                if out == "-" && status != "failed" {
                    let want = json!([{"asked": "-", "path": "-", "partial": null}]);
                    assert_eq!(delivery["files"], want, "{case}");
                }
                lengths.push(delivery["length"].clone());
            }
            assert_eq!(lengths[0], lengths[1], "{status} {format}");
        }
    }
}

#[test]
fn r19_p4_a_receiver_that_goes_away_leaves_a_partial_delivery() {
    use std::io::Read as _;
    let dir = Dir::new();
    let input = dir.input(&fixture("eac3-20-coupled.ec3").repeat(40));
    let log = dir.at("log.jsonl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", &input, "-o", "-", "--format", "pcm", "--json"])
        .args(["--events", &log])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut some = [0; 64];
    child.stdout.take().unwrap().read_exact(&mut some).unwrap();
    let ran = child.wait_with_output().unwrap();
    let said = text(&ran.stderr);
    assert_eq!(ran.status.code(), Some(141), "{said}");
    let last = said.lines().rfind(|line| line.starts_with('{')).unwrap();
    let last = document(last.as_bytes());
    assert_eq!(last["error_kind"], "receiver_closed");
    assert_eq!(last["exit_code"], 141);
    assert_eq!(last["delivery"]["status"], "partial", "{last}");
    assert_eq!(last["delivery"]["reason"], "receiver_closed", "{last}");
    assert_eq!(last["delivery"], finished(&log));
}

/// Gives a file a time of its own at which it was made: of two made in one
/// moment, one that is held can be taken for the other (docs/output.md).
#[cfg(windows)]
fn made_long_ago(path: &str) {
    use std::os::windows::fs::FileTimesExt as _;
    let made = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_created(made))
        .unwrap();
}

/// A whole output whose name another program holds says where it is.
#[cfg(windows)]
#[test]
fn r19_p4_an_output_that_cannot_have_its_name_is_partial() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let (truehd, joc) = ("authored-scene.mlp", "authored-scene.ec3");
    for (stream, args, name) in [
        (truehd, &[][..], "o.wav"),
        (truehd, &["-p", "all"], "o.p0.wav"),
        (truehd, &["--format", "damf"], "o.wav.atmos.audio"),
        (truehd, &["--format", "adm"], "o.wav.wav"),
        (joc, &["--format", "damf"], "o.wav.atmos.audio"),
        (joc, &["--format", "adm"], "o.wav.wav"),
        (joc, &["--render", "7.1.4"], "o.wav"),
    ] {
        let dir = Dir::new();
        let input = dir.input(&fixture(stream));
        let held = dir.at(name);
        fs::write(&held, b"old").unwrap();
        made_long_ago(&held);
        // read and write are shared, and the name is not given up
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&held)
            .unwrap();
        let (output, log) = (dir.at("o.wav"), dir.at("log.jsonl"));
        let mut line = vec!["decode", &input, "-o", &output, "--json", "--events", &log];
        line.extend(args);
        let ran = run(&line, None);
        assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
        let said = document(&ran.stdout);
        let delivery = named(&said["delivery"], &dir);
        assert_eq!(delivery["status"], "partial", "{said}");
        assert_eq!(delivery["reason"], "name_held", "{said}");
        assert_eq!(delivery["files"][0]["partial"], "name_held", "{said}");
        let tail = &delivery["length"]["flushed_tail_samples"];
        let made = if stream == joc {
            json!(1217)
        } else {
            Value::Null
        };
        assert_eq!(tail, &made, "{said}");
        assert_eq!(said["delivery"], finished(&log));
        if args.contains(&"all") {
            let member = &said["presentations"][0];
            assert_eq!(member["verdict"], "failed", "{said}");
            assert_eq!(member["delivery"]["reason"], "name_held", "{said}");
        }
        drop(hold);
    }
}

/// An output that does not get to the disk is no output, and has no length.
#[test]
fn r19_p4_an_output_that_is_not_on_the_disk_has_no_length() {
    for (stream, args, name) in [
        ("authored-scene.mlp", &[][..], ""),
        ("authored-scene.mlp", &["--format", "damf"], ".atmos"),
        ("authored-scene.mlp", &["--format", "adm"], ".wav"),
        ("authored-scene.mlp", &["--render", "7.1.4"], ""),
        ("authored-scene.ec3", &["--format", "damf"], ".atmos"),
        ("authored-scene.ec3", &["--drop-decoder-delay"], ""),
    ] {
        let dir = Dir::new();
        let input = dir.input(&fixture(stream));
        let (output, log) = (dir.at("o.fails-to-sync"), dir.at("log.jsonl"));
        // only what takes the place of an earlier file is forced to the disk
        fs::write(format!("{output}{name}"), b"old").unwrap();
        let mut line = vec!["decode", &input, "-o", &output, "--json", "--events", &log];
        line.extend(args);
        let ran = run(&line, None);
        let case = format!("{stream} {args:?}: {}", text(&ran.stderr));
        assert_eq!(ran.status.code(), Some(2), "{case}");
        let said = document(&ran.stdout);
        let delivery = &said["delivery"];
        assert_eq!(delivery["status"], "failed", "{case}{said}");
        assert_eq!(delivery["files"], json!([]), "{case}{said}");
        let length = &delivery["length"];
        assert_eq!(length["samples"], 0, "{case}{said}");
        assert_eq!(length["seconds"], 0.0, "{case}{said}");
        assert!(length["flushed_tail_samples"].is_null(), "{case}{said}");
        assert!(length["dropped_delay_samples"].is_null(), "{case}{said}");
        assert_eq!(*delivery, finished(&log), "{case}");
    }
}

/// The report of an object output takes its name once it is whole, as that of
/// samples does: one that cannot have it leaves the report that was there.
#[cfg(windows)]
#[test]
fn r19_p4_an_object_report_does_not_write_over_an_old_one() {
    use std::os::windows::fs::OpenOptionsExt as _;
    for asked in [&["--format", "damf"][..], &["--render", "5.1"]] {
        let dir = Dir::new();
        let input = dir.input(&fixture("authored-scene.mlp"));
        let (output, report) = (dir.at("o.wav"), dir.at("r.json"));
        fs::write(&report, b"old").unwrap();
        made_long_ago(&report);
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&report)
            .unwrap();
        let line = ["decode", &input, "-o", &output, "--report", &report];
        let ran = run(&[&line[..], asked].concat(), None);
        drop(hold);
        assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
        assert_eq!(fs::read(&report).unwrap(), b"old", "{asked:?}");
        let kept = document(&fs::read(dir.at("r.partial.json")).unwrap());
        assert_eq!(kept["delivery"]["status"], "complete", "{kept}");
    }
}

/// Members that end apart: each has its state, and the run the heaviest.
#[test]
fn r19_p4_a_run_of_several_members_has_the_heaviest_state() {
    let sound = programmes::programme("eac3-20-coupled.ec3", 0);
    let hurt = programmes::damaged(&programmes::programme("eac3-20-coupled.ec3", 1), 5..6);
    let stream = programmes::interleaved(&[
        programmes::Lane::from_start(sound),
        programmes::Lane::from_start(hurt),
    ]);
    let dir = Dir::new();
    let (input, output) = (dir.input(&stream), dir.at("o.wav"));
    let line = ["decode", &input, "-o", &output, "--programme", "all"];
    let ran = run(&[&line[..], &["--json"]].concat(), None);
    assert_eq!(ran.status.code(), Some(7), "{}", text(&ran.stderr));
    let said = document(&ran.stdout);
    let of = |k: usize| &said["programmes"][k]["delivery"];
    assert_eq!(of(0)["status"], "complete", "{said}");
    assert_eq!(of(1)["status"], "damaged", "{said}");
    assert_eq!(said["delivery"]["status"], "damaged", "{said}");
    assert_eq!(said["delivery"]["files"].as_array().unwrap().len(), 2);
    // beside one another, and not one after another
    assert_eq!(
        said["delivery"]["length"]["samples"],
        of(0)["length"]["samples"]
    );
}

/// Where one member has no output and another has, there is an output, and it
/// is a part of what was asked for.
#[test]
fn r19_p4_a_run_with_a_member_that_failed_is_partial() {
    let stream = programmes::interleaved(&[
        programmes::Lane::from_start(programmes::programme("eac3-20-coupled.ec3", 0)),
        programmes::Lane::from_start(programmes::programme("eac3-20-coupled.ec3", 1)),
    ]);
    for (taken, status, files) in [
        (&["o.g1.wav"][..], "partial", &["o.g0.wav"][..]),
        (&["o.g0.wav", "o.g1.wav"], "failed", &[]),
    ] {
        let dir = Dir::new();
        for name in taken {
            fs::create_dir(dir.at(name)).unwrap();
        }
        let (input, output) = (dir.input(&stream), dir.at("o.wav"));
        let log = dir.at("log.jsonl");
        let line = ["decode", &input, "-o", &output, "--programme", "all"];
        let ran = run(&[&line[..], &["--json", "--events", &log]].concat(), None);
        assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
        let said = document(&ran.stdout);
        let delivery = named(&said["delivery"], &dir);
        assert_eq!(delivery["status"], status, "{said}");
        let reason = (status == "partial").then_some("member_failed");
        assert_eq!(delivery["reason"], json!(reason), "{said}");
        assert_eq!(delivery["length"]["exact"], false, "{said}");
        let paths: Vec<&Value> = delivery["files"].as_array().unwrap().iter().collect();
        let paths: Vec<&str> = paths.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(paths, files, "{said}");
        assert_eq!(said["delivery"], finished(&log));
    }
}

/// Every command that takes `--json` writes one document where it fails, and
/// so does a decode whose options are refused once they are read.
#[test]
fn r19_p4_a_failed_run_writes_one_document() {
    let dir = Dir::new();
    let nothing = dir.input(&[0; 5000]);
    let absent = dir.at("absent.thd");
    let out = dir.at("o.wav");
    let real = dir.at("real.thd");
    fs::write(&real, fixture("truehd-20-44k.thd")).unwrap();
    for (args, kind) in [
        (vec!["info", &nothing], "no_stream"),
        (vec!["verify", &nothing], "no_stream"),
        (vec!["emdf", &nothing], "no_stream"),
        (vec!["oamd", &nothing], "no_stream"),
        (vec!["info", &absent], "io"),
        (vec!["verify", &absent], "io"),
        (vec!["au", &absent, "--index", "0"], "io"),
        (vec!["repair", &absent, "-o", &out], "io"),
        (vec!["decode", &absent, "-o", &out], "io"),
        (
            vec!["decode", &absent, "-o", &out, "--format", "damf"],
            "io",
        ),
        (vec!["decode", &absent, "-o", &out, "--render", "5.1"], "io"),
        (
            vec!["decode", &nothing, "-o", &out, "-p", "all"],
            "no_stream",
        ),
        (vec!["decode", &real, "-o", &out, "--core-only"], "refused"),
        (vec!["decode", &real, "-o", &out, "--fps", "25"], "error"),
        (vec!["rules", "no.such.rule"], "error"),
        (vec!["eac3-fields", &absent], "io"),
    ] {
        let decode = args[0] == "decode";
        let mut line = args.clone();
        line.push("--json");
        let ran = run(&line, None);
        let case = format!("{args:?}: {}", text(&ran.stderr));
        assert_eq!(ran.status.code(), Some(2), "{case}");
        let said = document(&ran.stdout);
        assert_eq!(said["verdict"], "failed", "{case}");
        assert_eq!(said["exit_code"], 2, "{case}");
        assert_eq!(said["error_kind"], kind, "{case}");
        let error = format!("error: {}", said["error"].as_str().unwrap());
        assert!(text(&ran.stderr).contains(&error), "{case}: {error}");
        if args[0] == "rules" {
            assert_eq!(said["stream"], Value::Null, "{case}");
        } else {
            assert_eq!(said["stream"], args[1], "{case}");
        }
        assert_eq!(said.get("delivery").is_some(), decode, "{case}");
        if decode {
            assert_eq!(said["delivery"]["status"], "failed", "{case}");
        }
        // and none where JSON is not asked for
        assert!(run(&args, None).stdout.is_empty(), "{case}");
    }
    assert!(!Path::new(&out).exists());
}

/// Of a stream of dependent substreams alone there is nothing to report, and
/// `info` and `verify` keep the exit codes they have for it: the document
/// says so where the report would be.
#[test]
fn r19_p4_nothing_to_report_is_a_document_too() {
    let mut stream = fixture("eac3-20-coupled.ec3");
    let size = (usize::from(stream[2] & 7) << 8 | usize::from(stream[3])) * 2 + 2;
    for frame in stream.chunks_mut(size) {
        frame[2] |= 0x40;
        oadec_eac3::repair::fix_crcs(frame).unwrap();
    }
    let dir = Dir::new();
    let input = dir.input(&stream);
    for (command, code) in [("info", 0), ("verify", 7)] {
        let ran = run(&[command, &input, "--json"], None);
        let case = format!("{command}: {}", text(&ran.stderr));
        assert_eq!(ran.status.code(), Some(code), "{case}");
        assert!(case.contains("no decodable frames"), "{case}");
        let said = document(&ran.stdout);
        assert_eq!(said["exit_code"], code, "{case}");
        assert_eq!(said["error_kind"], "no_stream", "{case}");
    }
}

/// A command line that does not parse is told in words alone: exit 2 with
/// nothing on standard output, and no log.
#[test]
fn r19_p4_a_command_line_that_does_not_parse_has_no_document() {
    let dir = Dir::new();
    let (input, log) = (
        dir.input(&fixture("truehd-20-44k.thd")),
        dir.at("log.jsonl"),
    );
    let ran = run(
        &[
            "decode",
            &input,
            "-o",
            "x",
            "--json",
            "--events",
            &log,
            "--no-such",
        ],
        None,
    );
    assert_eq!(ran.status.code(), Some(2));
    assert!(ran.stdout.is_empty());
    assert!(!ran.stderr.is_empty());
    assert!(!Path::new(&log).exists());
}

/// What prints text beside its JSON, or in its place, does not take `--json`:
/// it is refused as a command line, before anything is written.
#[test]
fn r19_p4_json_is_refused_where_text_would_stand_beside_it() {
    let dir = Dir::new();
    let input = dir.input(&fixture("authored-scene.mlp"));
    for args in [
        &["emdf", &input, "--dump", "1"][..],
        &["oamd", &input, "--dump", "1"],
        &["rules", "--markdown"],
    ] {
        assert_eq!(run(args, None).status.code(), Some(0), "{args:?}");
        let ran = run(&[args, &["--json"]].concat(), None);
        assert_eq!(ran.status.code(), Some(2), "{args:?}");
        assert!(ran.stdout.is_empty(), "{args:?}");
        assert!(text(&ran.stderr).contains("--json"), "{args:?}");
    }
}

/// `--json` with `--report -` writes one document, and `--report -` alone
/// leaves the text to standard error.
#[test]
fn r19_p4_standard_output_holds_one_document() {
    let samples = "eac3-20-coupled.ec3";
    for (stream, more) in [
        (samples, &[][..]),
        (samples, &["--programme", "all"]),
        ("authored-scene.mlp", &["--format", "damf"]),
        ("authored-scene.ec3", &["--format", "damf"]),
        (
            "authored-scene.mlp",
            &["--format", "damf", "--metadata-only"],
        ),
        ("authored-scene.mlp", &["--format", "adm"]),
        ("authored-scene.mlp", &["--render", "7.1.4"]),
        ("authored-scene.ec3", &["--render", "7.1.4"]),
    ] {
        for asked in [&["--report", "-"][..], &["--report", "-", "--json"]] {
            let dir = Dir::new();
            let input = dir.input(&fixture(stream));
            let output = dir.at("o.wav");
            let line = ["decode", &input, "-o", &output];
            let ran = run(&[&line[..], more, asked].concat(), None);
            let case = format!("{stream} {more:?} {asked:?}: {}", text(&ran.stderr));
            assert_eq!(ran.status.code(), Some(0), "{case}");
            assert_eq!(document(&ran.stdout)["delivery"]["status"], "complete");
        }
    }
}

/// A stream that carries programme 1 alone. The programme decoded where none
/// is named is 0, and its absence is said as that of a named one is.
#[test]
fn r19_p4_a_stream_without_programme_0_is_told_as_one() {
    let stream = programmes::joined(&programmes::programme("eac3-20-coupled.ec3", 1));
    let words = "programme 0 is not in the stream; the programmes it carries: 1";
    let dir = Dir::new();
    let input = dir.input(&stream);
    let output = dir.at("o.wav");
    let decode = ["decode", &input, "-o", &output];
    for (line, pipe) in [
        (vec!["info", &input], false),
        (vec!["verify", &input], false),
        (vec!["info", "-"], true),
        (vec!["verify", "-"], true),
        (vec!["verify", &input, "--decode"], false),
        (decode.to_vec(), false),
        (vec!["decode", "-", "-o", &output], true),
    ] {
        for json in [false, true] {
            let mut line = line.clone();
            if json {
                line.push("--json");
            }
            let ran = run(&line, pipe.then_some(&stream[..]));
            let case = format!("{line:?}: {}", text(&ran.stderr));
            assert_eq!(ran.status.code(), Some(2), "{case}");
            assert!(text(&ran.stderr).contains(words), "{case}");
            if json {
                let said = document(&ran.stdout);
                assert_eq!(said["error"], words, "{case}");
                assert_eq!(said["error_kind"], "no_stream", "{case}");
            } else {
                assert!(ran.stdout.is_empty(), "{case}");
            }
            assert!(!Path::new(&output).exists(), "{case}");
        }
    }
    for line in [
        vec!["info", &input, "--programme", "1"],
        vec!["verify", &input, "--programme", "1"],
        [&decode[..], &["--programme", "1"]].concat(),
        [&decode[..], &["--programme", "all"]].concat(),
    ] {
        let ran = run(&[&line[..], &["--json"]].concat(), None);
        assert_eq!(
            ran.status.code(),
            Some(0),
            "{line:?}: {}",
            text(&ran.stderr)
        );
        assert!(!ran.stdout.is_empty(), "{line:?}");
    }
}

/// The objects of a JOC stream end with samples reconstructed with silence
/// after its end, and the report says how many; no other output has them.
#[test]
fn r19_p4_the_flushed_tail_of_joc_objects_is_in_the_report() {
    let (joc, truehd) = ("authored-scene.ec3", "authored-scene.mlp");
    for (stream, args, tail) in [
        (joc, &["--format", "damf"][..], json!(1217)),
        (joc, &["--format", "adm"], json!(1217)),
        (joc, &["--render", "7.1.4"], json!(1217)),
        (joc, &["--format", "wav"], Value::Null),
        (joc, &["--format", "damf", "--metadata-only"], Value::Null),
        (truehd, &["--format", "damf"], Value::Null),
        (truehd, &["--render", "7.1.4"], Value::Null),
    ] {
        let dir = Dir::new();
        let (input, base) = (dir.input(&fixture(stream)), dir.at("o"));
        let line = ["decode", &input, "-o", &base, "--json"];
        let ran = run(&[&line[..], args].concat(), None);
        assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
        let said = document(&ran.stdout);
        let length = &said["delivery"]["length"];
        assert_eq!(length["flushed_tail_samples"], tail, "{args:?}: {said}");
    }
}
