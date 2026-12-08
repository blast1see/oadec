//! `--bext`: a `bext` chunk (EBU Tech 3285, version 1) in each WAVE file
//! a decode writes, its time reference the sample of the stream the file
//! begins at. Without the option the files are what they always were.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run oadec")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n")
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-bext-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(name: &str) -> PathBuf {
    let cli = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name);
    if cli.exists() {
        return cli;
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures")
        .join(name)
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The chunks of a WAVE file after `RIFF....WAVE`, in order.
fn chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    assert_eq!(bytes[..4], *b"RIFF");
    assert_eq!(bytes[8..12], *b"WAVE");
    let mut at = 12;
    let mut out = Vec::new();
    while at + 8 <= bytes.len() {
        let id: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        out.push((id, bytes[at + 8..(at + 8 + size).min(bytes.len())].to_vec()));
        at += 8 + size + size % 2;
    }
    out
}

fn ids(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<String> {
    chunks
        .iter()
        .map(|(id, _)| String::from_utf8_lossy(id).into_owned())
        .collect()
}

fn chunk<'a>(chunks: &'a [([u8; 4], Vec<u8>)], id: &[u8; 4]) -> &'a [u8] {
    &chunks
        .iter()
        .find(|(i, _)| i == id)
        .unwrap_or_else(|| panic!("a {} chunk", String::from_utf8_lossy(id)))
        .1
}

/// The time reference of a `bext` body, after checking what is fixed in it.
fn time_reference(bext: &[u8]) -> u64 {
    assert_eq!(bext.len(), 602, "version 1, no coding history");
    assert_eq!(&bext[256..261], b"oadec", "originator");
    assert_eq!(u16::from_le_bytes([bext[346], bext[347]]), 1, "version");
    assert!(bext[..256].iter().all(|&b| b == 0), "no description");
    assert!(bext[288..338].iter().all(|&b| b == 0), "no date nor time");
    assert!(bext[348..].iter().all(|&b| b == 0), "no UMID");
    u64::from_le_bytes(bext[338..346].try_into().unwrap())
}

fn announced(o: &Output) -> u64 {
    let said = stderr(o);
    said.split("starting at sample ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("the run says where it started: {said}"))
}

/// The time reference is the sample `--start` began at, 0 without it; the
/// chunk sits between `JUNK` and `fmt `, and the rest of the file is the
/// file without `--bext`, which has no `bext`.
#[test]
fn r11_p4_the_time_reference_is_where_the_decode_began() {
    let dir = temp("start");
    let input = fixture("authored-scene.mlp");
    for start in [None, Some("0.5")] {
        let mut args = vec!["decode", s(&input), "-p", "2"];
        if let Some(at) = start {
            args.extend_from_slice(&["--start", at]);
        }
        let plain = dir.join("plain.wav");
        let with = dir.join("with.wav");
        let ran = oadec(&[&args[..], &["-o", s(&plain)]].concat());
        assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
        let ran = oadec(&[&args[..], &["--bext", "-o", s(&with)]].concat());
        assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
        let want = start.map_or(0, |_| announced(&ran));
        assert!(start.is_none() || want > 0, "a start of 0.5 s is past 0");

        let plain = chunks(&std::fs::read(&plain).unwrap());
        let with = chunks(&std::fs::read(&with).unwrap());
        assert_eq!(
            ids(&plain),
            ["JUNK", "fmt ", "data"],
            "the file without --bext"
        );
        assert_eq!(ids(&with), ["JUNK", "bext", "fmt ", "data"]);
        assert_eq!(time_reference(chunk(&with, b"bext")), want, "{start:?}");
        for id in [b"JUNK", b"fmt ", b"data"] {
            assert!(chunk(&with, id) == chunk(&plain, id), "{start:?}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A split output's first part begins where `--start` began, as one file
/// does: the decode read as it arrives tells the part where.
#[test]
fn r11_p4_a_split_output_begins_where_the_start_began() {
    let dir = temp("split-start");
    let out = dir.join("s.wav");
    let ran = oadec(&[
        "decode",
        s(&fixture("authored-scene.mlp")),
        "-p",
        "2",
        "--start",
        "0.5",
        "--on-layout-change",
        "split",
        "--bext",
        "-o",
        s(&out),
    ]);
    assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
    let want = announced(&ran);
    assert!(want > 0);
    let c = chunks(&std::fs::read(&out).unwrap());
    assert_eq!(time_reference(chunk(&c, b"bext")), want);
    std::fs::remove_dir_all(&dir).ok();
}

/// The first access units of a TrueHD stream at 176.4 kHz, as many as
/// leave samples (160 a unit) whose count at 192 kHz is past a half: an
/// access unit's length is the low 12 bits of its first two bytes, in
/// 16-bit words.
fn units_rounding_up(stream: &[u8]) -> Vec<u8> {
    let mut ends = Vec::new();
    let mut at = 0;
    while at + 2 <= stream.len() {
        let words = usize::from(u16::from_be_bytes([stream[at], stream[at + 1]]) & 0xFFF);
        assert!(words > 0, "an access unit at {at}");
        at += 2 * words;
        ends.push(at.min(stream.len()));
    }
    let k = (1..ends.len())
        .rev()
        .find(|&k| (k as u64 * 160 * 192_000 % 176_400) * 2 >= 176_400)
        .expect("a count that rounds up");
    stream[..ends[k - 1]].to_vec()
}

/// Each part of a split output begins where the part before it ends, at
/// its own rate: a TrueHD stream from 44.1 kHz to 88.2 kHz, one from
/// 176.4 kHz to 192 kHz (a count that does not carry over whole, so
/// rounded), an E-AC-3 stream at 48 kHz throughout; each mono file of a part with the part's
/// reference.
#[test]
fn r11_p4_each_part_of_a_split_output_begins_where_the_one_before_ends() {
    let dir = temp("split");
    for (case, a, b) in [
        ("thd", "truehd-20-44k.thd", "truehd-51-88k.thd"),
        ("rate", "truehd-20-176k.thd", "truehd-20-192k.thd"),
        ("ec3", "eac3-20-coupled.ec3", "eac3-71-tones.ec3"),
    ] {
        let both = dir.join(format!("{case}.in"));
        let mut first = std::fs::read(fixture(a)).unwrap();
        if case == "rate" {
            first = units_rounding_up(&first);
        }
        let bytes = [first, std::fs::read(fixture(b)).unwrap()].concat();
        std::fs::write(&both, bytes).unwrap();
        let out = dir.join(format!("{case}.wav"));
        let ran = oadec(&[
            "decode",
            s(&both),
            "--on-layout-change",
            "split",
            "--bext",
            "-o",
            s(&out),
        ]);
        assert!(
            matches!(ran.status.code(), Some(0 | 7)),
            "{case}: {}",
            stderr(&ran)
        );
        let parts: Vec<PathBuf> = std::iter::once(out.clone())
            .chain(
                (2..)
                    .map(|k| dir.join(format!("{case}.{k:03}.wav")))
                    .take_while(|p| p.exists()),
            )
            .collect();
        assert!(parts.len() >= 2, "{case}");
        let mut want = 0u64;
        let mut rate_before = 0u32;
        let mut refs = Vec::new();
        for part in &parts {
            let c = chunks(&std::fs::read(part).unwrap());
            let fmt = chunk(&c, b"fmt ");
            let channels = u64::from(u16::from_le_bytes([fmt[2], fmt[3]]));
            let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
            let bytes = u64::from(u16::from_le_bytes([fmt[14], fmt[15]])) / 8;
            if rate_before != 0 && rate != rate_before {
                let exact = want * u64::from(rate);
                want = (exact + u64::from(rate_before) / 2) / u64::from(rate_before);
                if case == "rate" {
                    let left = exact % u64::from(rate_before);
                    assert!(
                        left * 2 >= u64::from(rate_before),
                        "the case rounds up, so a count cut down is caught: {left}"
                    );
                }
            }
            let got = time_reference(chunk(&c, b"bext"));
            assert_eq!(got, want, "{case}: {}", part.display());
            refs.push(got);
            want += chunk(&c, b"data").len() as u64 / (channels * bytes);
            rate_before = rate;
        }
        assert!(refs[1] > 0, "{case}");

        // the same parts, each split by channel
        let mono = dir.join(format!("{case}.m.wav"));
        let ran = oadec(&[
            "decode",
            s(&both),
            "--on-layout-change",
            "split",
            "--split-mono",
            "--bext",
            "-o",
            s(&mono),
        ]);
        assert!(
            matches!(ran.status.code(), Some(0 | 7)),
            "{case}: {}",
            stderr(&ran)
        );
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let Some(rest) = name.strip_prefix(&format!("{case}.m.")) else {
                continue;
            };
            // `<case>.m.<label>.wav` for the first part, `<case>.m.00k.<label>.wav` after
            let k = rest
                .split('.')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .map_or(0, |k| k - 1);
            let c = chunks(&std::fs::read(&path).unwrap());
            assert_eq!(time_reference(chunk(&c, b"bext")), refs[k], "{name}");
            seen += 1;
        }
        assert!(seen > parts.len(), "{case}: every channel of every part");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A render writes the chunk too; it takes no `--start`, so it begins at 0.
#[test]
fn r11_p4_a_render_writes_the_chunk_too() {
    let dir = temp("render");
    let out = dir.join("r.wav");
    let ran = oadec(&[
        "decode",
        s(&fixture("authored-scene.ec3")),
        "--render",
        "2.0",
        "--bext",
        "-o",
        s(&out),
    ]);
    assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
    let c = chunks(&std::fs::read(&out).unwrap());
    assert_eq!(ids(&c)[..2], ["JUNK", "bext"]);
    assert_eq!(time_reference(chunk(&c, b"bext")), 0);
    std::fs::remove_dir_all(&dir).ok();
}

/// Anything but a WAVE file is refused, before anything is written.
#[test]
fn r11_p4_bext_is_refused_where_there_is_no_wave_file() {
    let dir = temp("refused");
    let input = fixture("truehd-51-88k.thd");
    let out = dir.join("o.out");
    let o = s(&out);
    for args in [
        vec!["--format", "pcm", "-o", o],
        vec!["--format", "caf", "-o", o],
        vec!["--format", "w64", "-o", o],
        vec!["--format", "damf", "-o", o],
        vec!["--format", "adm", "-o", o],
        vec!["-o", "-"],
    ] {
        let ran = oadec(&[&["decode", s(&input), "--bext"][..], &args[..]].concat());
        assert_eq!(ran.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&ran).contains("--bext writes a chunk of a WAVE file"),
            "{args:?}: {}",
            stderr(&ran)
        );
        assert!(ran.stdout.is_empty(), "{args:?}");
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "nothing written"
    );
    std::fs::remove_dir_all(&dir).ok();
}
