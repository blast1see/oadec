//! The object outputs of a TrueHD stream whose major sync and first Object
//! Audio Metadata place the elements in other columns.
//!
//! The audio of an object output is laid out as the major sync says, a
//! column an element, and the metadata finds its element by id. Where an
//! element moves from one column to another between the two, the metadata
//! of an element would be written for the audio of another: DAMF and ADM
//! refuse the stream before anything is written. Where they agree column for
//! column, the output is what it was.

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

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-columns-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The CRC-16 of a TrueHD major sync (polynomial 0x002D), as
/// `tools/thd_patch_major_sync.py` computes it.
fn major_sync_crc(data: &[u8]) -> u16 {
    let entry = |i: u16| {
        let mut c = i << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x002D
            } else {
                c << 1
            };
        }
        c
    };
    data.iter()
        .fold(0u16, |c, &b| entry(c >> 8) ^ (c << 8) ^ u16::from(b))
}

/// `stream` with bit `bit` (counted from the format sync) of every major
/// sync set to `value`, and its CRC mended.
fn with_major_sync_bit(stream: &[u8], bit: usize, value: bool) -> Vec<u8> {
    let mut d = stream.to_vec();
    let mut patched = 0;
    let mut from = 0;
    while let Some(at) = d[from..]
        .windows(4)
        .position(|w| w == [0xF8, 0x72, 0x6F, 0xBA])
        .map(|p| p + from)
    {
        from = at + 1;
        let crc_at = (24..80).step_by(2).find(|&k| {
            at + k + 2 <= d.len()
                && major_sync_crc(&d[at..at + k]) == u16::from_be_bytes([d[at + k], d[at + k + 1]])
        });
        let Some(k) = crc_at else { continue };
        let (byte, mask) = (at + bit / 8, 0x80u8 >> (bit % 8));
        if value {
            d[byte] |= mask;
        } else {
            d[byte] &= !mask;
        }
        let crc = major_sync_crc(&d[at..at + k]);
        d[at + k..at + k + 2].copy_from_slice(&crc.to_be_bytes());
        patched += 1;
    }
    assert!(patched > 0, "no major sync");
    d
}

/// The files of a directory.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Bit 229 of the major sync says the 16-channel presentation has no LFE:
/// its objects begin at column 0, where the metadata has the LFE. DAMF and
/// ADM refuse the stream, saying where the two part, and write nothing.
#[test]
fn an_element_that_moves_to_another_column_is_refused() {
    let dir = temp("moved");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let input = dir.join("moved.mlp");
    std::fs::write(&input, with_major_sync_bit(&stream, 229, false)).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for (format, name) in [("damf", "d"), ("adm", "a")] {
        let o = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--format",
            format,
            "-o",
            out.join(name).to_str().unwrap(),
        ]);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(2), "{format}: {said}");
        assert!(
            said.contains(
                "the major sync puts object 10 in column 0 of the audio and the first Object \
                 Audio Metadata puts bed channel LFE there (12 elements and 12); the metadata \
                 of an element would be written for the audio of another, so nothing is written"
            ),
            "{format}: {said}"
        );
        assert_eq!(files(&out), Vec::<String>::new(), "{format}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The events of an element `text` holds in a DAMF metadata file, by id.
fn damf_events(text: &str) -> Vec<(u32, String)> {
    let mut events: Vec<(u32, String)> = Vec::new();
    for line in text.lines() {
        if let Some(id) = line.strip_prefix("  - ID: ") {
            events.push((id.parse().unwrap(), String::new()));
        } else if line.starts_with("    ")
            && let Some((_, body)) = events.last_mut()
        {
            body.push_str(line);
            body.push('\n');
        }
    }
    events
}

/// A major sync of an object fewer than its metadata (bit 227) has no
/// column for the metadata's last object, id 20: its events are counted and
/// left out of DAMF and ADM, as a render leaves them out, and the run says
/// how many. Every other event is written as from the stream as it is.
#[test]
fn events_of_an_element_the_audio_has_no_column_of_are_left_out() {
    let dir = temp("left-out");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    let line = "warning: 2 events of elements the programme of the audio does not have (id 20) \
                were left out: no column of the audio is theirs";
    let mut metadata = Vec::new();
    for (input, tag) in [(fixture("authored-scene.mlp"), "same"), (fewer, "fewer")] {
        for format in ["damf", "adm"] {
            let base = dir.join(format!("{tag}-{format}"));
            let o = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "-o",
                base.to_str().unwrap(),
            ]);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{tag} {format}: {said}");
            assert_eq!(
                said.contains(line),
                tag == "fewer",
                "{tag} {format}: {said}"
            );
            assert!(
                !said.contains("were left out") || tag == "fewer",
                "{tag} {format}: {said}"
            );
        }
        let text = std::fs::read_to_string(dir.join(format!("{tag}-damf.atmos.metadata"))).unwrap();
        metadata.push(damf_events(&text));
    }
    let (same, fewer) = (&metadata[0], &metadata[1]);
    assert_eq!(same.iter().filter(|(id, _)| *id == 20).count(), 2);
    let expected: Vec<_> = same.iter().filter(|(id, _)| *id != 20).cloned().collect();
    assert_eq!(fewer, &expected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the two agree column for column, the object outputs are written as
/// before: the stream as it is, and one whose major sync says an object
/// fewer than its metadata (bit 227, the last of the channel count), whose
/// difference is said as it was.
#[test]
fn programmes_that_agree_column_for_column_are_written() {
    let dir = temp("agree");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    for (input, tag) in [(fixture("authored-scene.mlp"), "same"), (fewer, "fewer")] {
        for format in ["damf", "adm"] {
            let base = dir.join(format!("{tag}-{format}"));
            let o = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "-o",
                base.to_str().unwrap(),
            ]);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{tag} {format}: {said}");
            assert_eq!(
                said.contains(
                    "the OAMD program (1 bed channels, 11 objects) differs from the major sync \
                     (1 bed channels, 10 objects)"
                ),
                tag == "fewer",
                "{tag} {format}: {said}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
