//! What `oadec compare` calls the same (round 19): a reference that holds
//! anything the decoded stream does not is never a match, however little
//! it is.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A stream, the samples `decode` makes of it, and where to put references.
struct Case {
    dir: PathBuf,
    stream: PathBuf,
    samples: Vec<u8>,
    args: &'static [&'static str],
}

impl Case {
    fn new(tag: &str, stream: &str, decode: &[&str], args: &'static [&'static str]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oadec-cli-compare-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stream = fixture(stream);
        let pcm = dir.join("ours.pcm");
        let mut asked = vec!["decode", stream.to_str().unwrap(), "--format", "pcm", "-o"];
        asked.push(pcm.to_str().unwrap());
        asked.extend(decode);
        let run = oadec(&asked);
        assert_eq!(run.status.code(), Some(0), "{}", text(&run.stderr));
        let samples = std::fs::read(&pcm).unwrap();
        Self {
            dir,
            stream,
            samples,
            args,
        }
    }

    /// The exit code of `compare` against `reference`, and what it printed.
    fn compare(&self, reference: &[u8], extra: &[&str]) -> (Option<i32>, String) {
        let path = self.dir.join("reference.pcm");
        std::fs::write(&path, reference).unwrap();
        let mut asked = vec!["compare", self.stream.to_str().unwrap(), "-r"];
        asked.push(path.to_str().unwrap());
        asked.extend(self.args);
        asked.extend(extra);
        let run = oadec(&asked);
        (run.status.code(), text(&run.stdout))
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Eight channels of 24 bits: 24 bytes for one sample of every channel.
fn truehd(tag: &str) -> Case {
    Case::new(
        tag,
        "authored-scene.mlp",
        &["-p", "2"],
        &["--reference-format", "s24le"],
    )
}

/// Bytes after the last sample that make no whole sample of every channel
/// were divided away: the lengths agreed and the result was BIT-EXACT.
#[test]
fn truehd_bytes_left_over_at_the_end_are_a_difference() {
    let case = truehd("left-over");
    let end = case.samples.len();
    let (code, said) = case.compare(&case.samples, &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("lengths agree"), "{said}");
    assert!(said.contains("result: BIT-EXACT"), "{said}");
    assert!(!said.contains("left over"), "{said}");
    // part of one channel's sample, one channel's sample, all but a byte
    for more in [1usize, 3, 23] {
        let longer = [&case.samples[..], &vec![0; more]].concat();
        let (code, said) = case.compare(&longer, &[]);
        assert_eq!(code, Some(7), "{more}: {said}");
        assert!(said.contains("result: DIFFERENT"), "{more}: {said}");
        assert!(!said.contains("lengths agree"), "{more}: {said}");
        let line = format!(
            "reference has {more} bytes left over from byte {end}: no whole sample of 8 channels"
        );
        assert!(said.contains(&line), "{more}: {said}");
    }
    // a whole sample more, and a part of one behind it
    let longer = [&case.samples[..], &[0; 26]].concat();
    let (code, said) = case.compare(&longer, &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("continues for 1 more samples"), "{said}");
    let line = format!("2 bytes left over from byte {}", end + 24);
    assert!(said.contains(&line), "{said}");
}

/// A header skipped too short leaves its last bytes in front of the samples
/// and as many over at the end; one skipped too far, a reference cut inside
/// a sample, and an empty one end early. The place is a byte of the file.
#[test]
fn truehd_a_wrong_skip_or_a_cut_reference_is_a_difference() {
    let case = truehd("skip");
    let headed = [&[0; 44][..], &case.samples].concat();
    let (code, said) = case.compare(&headed, &["--reference-skip", "44"]);
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = case.compare(&headed, &["--reference-skip", "41"]);
    assert_eq!(code, Some(7), "{said}");
    let line = format!("3 bytes left over from byte {}", headed.len() - 3);
    assert!(said.contains(&line), "{said}");
    assert!(!said.contains("lengths agree"), "{said}");
    let (code, said) = case.compare(&headed, &["--reference-skip", "47"]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("ended before the decoded stream"), "{said}");
    let (code, said) = case.compare(&case.samples[..case.samples.len() - 1], &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("ended before the decoded stream"), "{said}");
    let line = format!("2 bytes left over from byte {}", case.samples.len() - 3);
    assert!(said.contains(&line), "{said}");
    let (code, said) = case.compare(&[], &[]);
    assert_eq!(code, Some(7), "{said}");
    assert!(said.contains("result: DIFFERENT"), "{said}");
    assert!(!said.contains("left over"), "{said}");
}
