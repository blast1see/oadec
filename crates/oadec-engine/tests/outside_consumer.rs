//! `oadec_engine::object_stream` as a crate outside the workspace has it:
//! with a manifest of its own that names the crates it uses, and none of the
//! features and dependencies the tests of the workspace add.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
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
        ObjectFinding::Gap { unit: _, first_sample: _, offset: _, bytes: _, samples: _ } => {}
        ObjectFinding::CarrierCrc { unit: _, status: _ } => {}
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

/// Checks one program of the crate in `dir`: whether it compiles, and what the
/// compiler said. What is built is kept from run to run and shared: cargo
/// locks it.
fn check(dir: &Path, bin: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO"))
        .args(["check", "--offline", "--color", "never", "--bin", bin])
        .arg("--target-dir")
        .arg(Path::new(env!("CARGO_TARGET_TMPDIR")).join("outside-consumer-target"))
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The examples compile there as they stand. A match on a finding or on a stop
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

    for example in ["object_dump", "object_render"] {
        let (compiles, said) = check(dir, example);
        assert!(compiles, "{said}");
    }

    let (compiles, said) = check(dir, "closed");
    assert!(!compiles);
    assert_eq!(said.matches("error[E0638]").count(), 7, "{said}");
    assert_eq!(said.matches("error[").count(), 7, "{said}");

    let (compiles, said) = check(dir, "keeps");
    assert!(!compiles);
    assert!(said.contains("lifetime may not live long enough"), "{said}");
}
