//! `oadec_engine::object_stream` as a crate outside the workspace has it:
//! with a manifest of its own that names the crates it uses, and none of the
//! features and dependencies the tests of the workspace add.

use std::{fs, path::Path, process::Command};

/// What it depends on: the engine, the crate of the metadata in a payload,
/// and what it writes with.
const MANIFEST: &str = r#"
[package]
name = "outside-consumer"
version = "0.0.0"
edition = "2024"

[dependencies]
anyhow = "1"
oadec-emdf = { path = 'CRATES/oadec-emdf' }
oadec-engine = { path = 'CRATES/oadec-engine' }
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

/// Checks one program of the crate in `dir`: whether it compiles, and what the
/// compiler said.
fn check(dir: &Path, bin: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO"))
        .args(["check", "--offline", "--color", "never", "--bin", bin])
        .arg("--target-dir")
        .arg(dir.join("target"))
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The example compiles there as it stands. A match on a finding or on a stop
/// that leaves no room for more fields does not, and neither does a sink that
/// keeps what it is lent.
#[test]
fn a_crate_outside_the_workspace_compiles_the_example() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = engine.parent().unwrap();
    // kept from run to run, as the other things built are
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("outside-consumer");
    let bin = dir.join("src/bin");
    fs::create_dir_all(&bin).unwrap();
    let manifest = MANIFEST.replace("CRATES", crates.to_str().unwrap());
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    // the versions the workspace was built with, which are here already
    fs::copy(crates.join("../Cargo.lock"), dir.join("Cargo.lock")).unwrap();
    fs::copy(
        engine.join("examples/object_dump.rs"),
        bin.join("object_dump.rs"),
    )
    .unwrap();
    fs::write(bin.join("closed.rs"), CLOSED).unwrap();
    fs::write(bin.join("keeps.rs"), KEEPS).unwrap();

    let (compiles, said) = check(&dir, "object_dump");
    assert!(compiles, "{said}");

    let (compiles, said) = check(&dir, "closed");
    assert!(!compiles);
    assert_eq!(said.matches("error[E0638]").count(), 7, "{said}");
    assert_eq!(said.matches("error[").count(), 7, "{said}");

    let (compiles, said) = check(&dir, "keeps");
    assert!(!compiles);
    assert!(said.contains("lifetime may not live long enough"), "{said}");
}
