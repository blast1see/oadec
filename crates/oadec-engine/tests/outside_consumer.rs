//! `oadec_engine::object_stream` as a crate outside the workspace has it:
//! with a manifest of its own that names the crates it uses, and none of the
//! features and dependencies the tests of the workspace add.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// What it depends on: the engine, the crate of the metadata in a payload,
/// those of the programme and the panner, and what it writes with.
const MANIFEST: &str = r#"
[package]
name = "outside-consumer"
version = "0.0.0"
edition = "2024"

[dependencies]
anyhow = "1"
oadec-emdf = { path = OADEC_EMDF }
oadec-engine = { path = OADEC_ENGINE }
oadec-render = { path = OADEC_RENDER }
oadec-spatial = { path = OADEC_SPATIAL }
serde_json = "1"

[workspace]
"#;

/// Matches every variant that can gain a field as if it could not.
const CLOSED: &str = r"
use oadec_engine::object_stream::{ObjectEnd, ObjectFinding};

fn finding(finding: ObjectFinding<'_>) {
    match finding {
        ObjectFinding::Branch { unit: _, first_sample: _, branch: _ } => {}
        ObjectFinding::Duplicate { unit: _, first_sample: _ } => {}
        ObjectFinding::MissedOutput { first_sample: _, shortfall: _ } => {}
        ObjectFinding::Gap { unit: _, first_sample: _, offset: _, bytes: _, samples: _, at_sample: _ } => {}
        ObjectFinding::CarrierCrc { unit: _, status: _ } => {}
        ObjectFinding::ObjectsBegin { unit: _, at_sample: _ } => {}
        ObjectFinding::Damaged { unit: _, count: _, reason: _ } => {}
        _ => {}
    }
}

fn end(end: ObjectEnd) {
    match end {
        ObjectEnd::Stopped { stats: _, change: _ } => {}
        _ => {}
    }
}

fn main() {
    let _ = (finding, end);
}
";

/// Keeps the samples it is lent.
const KEEPS: &str = r"
use oadec_engine::object_stream::{ObjectEvent, ObjectSink, SinkResult};

struct Keeps<'a>(Vec<&'a [i32]>);

impl ObjectSink for Keeps<'_> {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        if let ObjectEvent::Pcm(block) = event {
            self.0.push(block.pcm);
        }
        Ok(())
    }
}

fn main() {
    let _ = Keeps(Vec::new());
}
";

/// The folder of the crate, one to a process, gone when the test ends however
/// it ends.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let name = format!("outside-consumer-{}", std::process::id());
        let folder = Self(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
        fs::create_dir_all(folder.0.join("src/bin")).unwrap();
        folder
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `path` as a string of a manifest, whatever characters it has.
fn quoted(path: &Path) -> String {
    serde_json::to_string(path.to_str().unwrap()).unwrap()
}

/// What is built is kept from run to run and shared: cargo locks it.
fn target() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("outside-consumer-target")
}

/// Checks one program of the crate in `dir`: whether it compiles, and what the
/// compiler said.
fn check(dir: &Path, bin: &str) -> (bool, String) {
    cargo("check", dir, bin)
}

fn cargo(command: &str, dir: &Path, bin: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO"))
        .args([command, "--offline", "--color", "never", "--bin", bin])
        .arg("--target-dir")
        .arg(target())
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The renderer as a program: what it leaves on the disk and how it exits for
/// an input it refuses, one with damage, and one without from standard input.
fn runs(dir: &Path, program: &Path) {
    let scene = "../oadec-cli/tests/fixtures/authored-scene.ec3";
    let scene = Path::new(env!("CARGO_MANIFEST_DIR")).join(scene);
    let mut damaged = fs::read(&scene).unwrap();
    // the checksum of a frame in the middle
    let frame = damaged.len() / 63;
    damaged[31 * frame - 1] ^= 1;
    let (input, output) = (dir.join("input"), dir.join("output.f32le"));
    let run = |input: &Path, stdin: Stdio| {
        let out = Command::new(program)
            .args([input, &output])
            .stdin(stdin)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), said)
    };

    fs::write(&input, b"").unwrap();
    let (code, said) = run(&input, Stdio::null());
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("no decodable object programme"), "{said}");
    assert!(!output.exists());

    fs::write(&input, damaged).unwrap();
    let (code, said) = run(&input, Stdio::null());
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("all 96512 samples are written, but the stream has 1 errors"),
        "{said}"
    );
    let whole = 96512 * 12 * 4;
    assert_eq!(fs::metadata(&output).unwrap().len(), whole);
    // what is there is not written over
    let stdin = || Stdio::from(fs::File::open(&scene).unwrap());
    assert_eq!(run(Path::new("-"), stdin()).0, Some(1));
    assert_eq!(fs::metadata(&output).unwrap().len(), whole);

    fs::remove_file(&output).unwrap();
    let (code, said) = run(Path::new("-"), stdin());
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(fs::metadata(&output).unwrap().len(), whole);
}

/// The examples compile there as they stand, and the renderer runs. A match on a finding or on a stop
/// that leaves no room for more fields does not, and neither does a sink that
/// keeps what it is lent.
#[test]
fn a_crate_outside_the_workspace_compiles_the_examples() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = engine.parent().unwrap();
    let folder = Folder::new();
    let dir = &folder.0;
    let bin = dir.join("src/bin");
    let manifest = MANIFEST
        .replace("OADEC_EMDF", &quoted(&crates.join("oadec-emdf")))
        .replace("OADEC_ENGINE", &quoted(engine))
        .replace("OADEC_RENDER", &quoted(&crates.join("oadec-render")))
        .replace("OADEC_SPATIAL", &quoted(&crates.join("oadec-spatial")));
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    // the versions the workspace was built with, which are here already
    fs::copy(crates.join("../Cargo.lock"), dir.join("Cargo.lock")).unwrap();
    for example in ["object_dump", "object_render"] {
        let name = format!("{example}.rs");
        fs::copy(engine.join("examples").join(&name), bin.join(&name)).unwrap();
    }
    fs::write(bin.join("closed.rs"), CLOSED).unwrap();
    fs::write(bin.join("keeps.rs"), KEEPS).unwrap();

    let (compiles, said) = check(dir, "object_dump");
    assert!(compiles, "{said}");
    let (compiles, said) = cargo("build", dir, "object_render");
    assert!(compiles, "{said}");
    // a copy of its own: another process can build the shared one anew
    let program = dir.join(format!("object_render{}", std::env::consts::EXE_SUFFIX));
    fs::copy(
        target().join("debug").join(program.file_name().unwrap()),
        &program,
    )
    .unwrap();
    runs(dir, &program);

    let (compiles, said) = check(dir, "closed");
    assert!(!compiles);
    assert_eq!(said.matches("error[E0638]").count(), 8, "{said}");
    assert_eq!(said.matches("error[").count(), 8, "{said}");

    let (compiles, said) = check(dir, "keeps");
    assert!(!compiles);
    assert!(said.contains("lifetime may not live long enough"), "{said}");
}
