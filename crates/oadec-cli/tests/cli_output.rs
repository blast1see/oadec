//! The forms of a decode to samples: a mono file of each channel
//! (`--split-mono`), the sample format (`--sample-format`), and the CAF and
//! Wave64 containers (`--format caf|w64`), on every path a decode to samples
//! takes: a TrueHD file, the objects of presentation 3, an E-AC-3 file, the
//! decode read as it arrives (`--json`), every presentation and programme,
//! and a render. What each form writes is held to the default output it is a
//! form of, sample for sample: the same samples, or the same samples by the
//! one rule that turns floats into integers.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "support/hrir.rs"]
mod hrir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn eac3_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-eac3/tests/fixtures")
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

#[track_caller]
fn ok(o: &Output) {
    assert!(o.status.success(), "{}", stderr(o));
}

#[track_caller]
fn refused(o: &Output, words: &str) {
    assert_eq!(o.status.code(), Some(2), "{}", stderr(o));
    assert!(stderr(o).contains(words), "{}", stderr(o));
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-output-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn r14_p1_an_unaccepted_input_preserves_existing_outputs() {
    let dir = temp("unaccepted");
    let missing = dir.join("missing.thd");
    let empty = dir.join("empty.thd");
    let noise = dir.join("noise.thd");
    std::fs::write(&empty, []).unwrap();
    std::fs::write(&noise, [0; 70_000]).unwrap();
    for (options, names) in [
        (&[][..], &["out.wav"][..]),
        (&["--format", "pcm"], &["out.wav"]),
        (&["--format", "caf"], &["out.wav"]),
        (&["--format", "w64"], &["out.wav"]),
        (&["--split-mono"], &["out.L.wav"]),
        (
            &["--on-layout-change", "split"],
            &["out.wav", "out.002.wav"],
        ),
        (&["-p", "all"], &["out.p0.wav"]),
        (&["--programme", "all"], &["out.g0.wav"]),
        (&["--render", "2.0"], &["out.wav"]),
        (
            &["--format", "damf"],
            &[
                "out.wav.atmos",
                "out.wav.atmos.audio",
                "out.wav.atmos.metadata",
            ],
        ),
        (&["--format", "adm"], &["out.wav.wav"]),
        (
            &["--report", s(&dir.join("unused.json"))],
            &["out.wav", "unused.json"],
        ),
        (
            &[
                "--format",
                "adm",
                "--loss-report",
                s(&dir.join("loss.json")),
            ],
            &["out.wav.wav", "loss.json"],
        ),
    ] {
        for input in [&missing, &empty, &noise, &dir] {
            for name in names {
                std::fs::write(dir.join(name), b"old output").unwrap();
            }
            let output = dir.join("out.wav");
            let mut args = vec!["decode", s(input), "-o", s(&output)];
            args.extend_from_slice(options);
            let got = oadec(&args);
            assert_eq!(got.status.code(), Some(2), "{args:?}: {}", stderr(&got));
            for name in names {
                let path = dir.join(name);
                assert_eq!(
                    std::fs::read(&path).as_deref().ok(),
                    Some(&b"old output"[..]),
                    "{args:?}, {name}"
                );
                std::fs::remove_file(path).unwrap();
            }
            let got = oadec(&args);
            assert_eq!(got.status.code(), Some(2), "{args:?}: {}", stderr(&got));
            assert!(!output.is_file(), "{args:?}");
            for name in names {
                assert!(!dir.join(name).exists(), "{args:?}, {name}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn r14_p1_an_output_cannot_replace_the_input() {
    let dir = temp("same-input");
    let input = dir.join("input.mlp");
    let alias = dir.join("same.wav");
    let original = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    std::fs::write(&input, &original).unwrap();
    std::fs::hard_link(&input, &alias).unwrap();
    let mut outputs = vec![input.clone(), alias.clone()];
    if cfg!(windows) {
        outputs.push(dir.join("INPUT.MLP"));
    }
    for output in &outputs {
        let got = oadec(&["decode", s(&input), "-o", s(output)]);
        refused(&got, "is the input file");
        assert_eq!(std::fs::read(&input).unwrap(), original);
        assert_eq!(std::fs::read(&alias).unwrap(), original);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt as _;

        let other = dir.join("separate.wav");
        let file = std::fs::File::create(&other).unwrap();
        let created = std::fs::metadata(&input).unwrap().created().unwrap();
        file.set_times(std::fs::FileTimes::new().set_created(created))
            .unwrap();
        drop(file);
        ok(&oadec(&["decode", s(&input), "-o", s(&other)]));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn r14_p1_a_decode_shares_the_input_with_a_writer() {
    let dir = temp("shared-input");
    let input = dir.join("input.mlp");
    let original = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    std::fs::write(&input, &original).unwrap();
    let writer = std::fs::File::options().append(true).open(&input).unwrap();
    let output = dir.join("out.wav");
    for options in [&[][..], &["--json"][..], &["-p", "all", "--json"][..]] {
        let mut args = vec!["decode", s(&input), "-o", s(&output)];
        args.extend_from_slice(options);
        ok(&oadec(&args));
    }
    let alias = dir.join("input-link.mlp");
    std::fs::hard_link(&input, &alias).unwrap();
    refused(
        &oadec(&["decode", s(&input), "-o", s(&alias)]),
        "is the input file",
    );
    assert_eq!(std::fs::read(&input).unwrap(), original);
    drop(writer);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(any(windows, unix))]
#[test]
fn r14_p1_reports_can_be_written_to_the_null_device() {
    #[cfg(windows)]
    let devices = ["NUL", r"\\.\NUL"];
    #[cfg(unix)]
    let devices = ["/dev/null"];
    let dir = temp("null-report");
    let input = fixture("authored-scene.mlp");
    let wave = dir.join("out.wav");
    let adm = dir.join("adm");
    for device in devices {
        for option in ["--report", "--pipeline-stats"] {
            ok(&oadec(&[
                "decode",
                s(&input),
                "-o",
                s(&wave),
                option,
                device,
            ]));
            assert!(std::fs::metadata(&wave).unwrap().len() > 104);
        }
        ok(&oadec(&[
            "decode",
            s(&input),
            "-o",
            s(&adm),
            "--format",
            "adm",
            "--loss-report",
            device,
        ]));
        assert!(adm.with_extension("wav").is_file());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn r14_p1_a_render_close_error_takes_back_its_files() {
    assert_render_close_rollback("render-close", false);
}

#[test]
fn r14_p1_a_split_render_close_error_takes_back_its_files() {
    assert_render_close_rollback("render-close-split", true);
}

/// The last block of the render, which its close writes, holds samples that
/// are no numbers. A block is 4096 frames. A stream shorter than one fails
/// with nothing written; one of eight frames, under a response that comes
/// two blocks late, with two blocks in the file, which an output given up
/// would keep as partial.
fn assert_render_close_rollback(tag: &str, split: bool) {
    let directions: Vec<_> = (0..360)
        .step_by(30)
        .flat_map(|a| [0.0, 45.0].map(|e| [f64::from(a), e, 1.2]))
        .collect();
    let data = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    for (case, bytes, late) in [("first", 4000, 0), ("last", 8 * 1792, 2 * 4096)] {
        let dir = temp(&format!("{tag}-{case}"));
        let input = dir.join("short.ec3");
        std::fs::write(&input, &data[..bytes]).unwrap();
        let taps = late + 64;
        let mut response = vec![0.0; taps * 2];
        response[late * 2..].fill(3e38);
        let hrir = hrir::write(
            &dir,
            "overflow",
            48_000,
            taps,
            &directions,
            &response.repeat(directions.len()),
        );
        let output = dir.join("out.wav");
        let mut args = vec![
            "decode",
            s(&input),
            "-o",
            s(&output),
            "--render",
            "binaural",
            "--hrir",
            s(&hrir),
        ];
        if split {
            args.push("--split-mono");
        }
        let before = std::fs::read_dir(&dir).unwrap().count();
        let got = oadec(&args);
        refused(&got, "not a finite number");
        let said = String::from_utf8_lossy(&got.stderr);
        let at: usize = said
            .split_once("the render stops at frame ")
            .and_then(|(_, n)| n.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{said}"));
        assert!((late..late + 4096).contains(&at), "{case}: {said}");
        // under no name, a partial one neither: the samples there are no
        // whole render
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            before,
            "{case}: {said}"
        );
        assert!(!said.contains("partial"), "{case}: {said}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn r14_p1_generated_outputs_and_reports_cannot_replace_the_input() {
    let dir = temp("generated-input");
    let output = dir.join("out");
    let report = dir.join("report.json");
    let input = dir.join("input");
    for (source, options, name) in [
        ("authored-scene.mlp", &["--split-mono"][..], "out.L"),
        ("authored-scene.mlp", &["-p", "all"][..], "out.p2"),
        ("authored-scene.ec3", &["--programme", "all"][..], "out.g0"),
        ("authored-scene.mlp", &["--render", "2.0"][..], "out"),
        (
            "authored-scene.mlp",
            &["--format", "damf"][..],
            "out.atmos.metadata",
        ),
        ("authored-scene.mlp", &["--format", "adm"][..], "out.wav"),
        (
            "authored-scene.ec3",
            &["--format", "damf"][..],
            "out.atmos.audio",
        ),
        (
            "authored-scene.mlp",
            &["--report", s(&report)][..],
            "report.json",
        ),
        (
            "authored-scene.mlp",
            &["--format", "adm", "--loss-report", s(&report)][..],
            "report.json",
        ),
    ] {
        let fixture = std::fs::read(fixture(source)).unwrap();
        std::fs::write(&input, &fixture).unwrap();
        let alias = dir.join(name);
        std::fs::hard_link(&input, &alias).unwrap();
        let another_presentation = dir.join("out.p0");
        if name == "out.p2" {
            std::fs::write(&another_presentation, b"previous presentation").unwrap();
        }
        let mut args = vec!["decode", s(&input), "-o", s(&output)];
        args.extend_from_slice(options);
        let got = oadec(&args);
        refused(&got, "is the input file");
        assert_eq!(std::fs::read(&input).unwrap(), fixture, "{args:?}");
        assert_eq!(std::fs::read(&alias).unwrap(), fixture, "{args:?}");
        if name == "out.p2" {
            assert_eq!(
                std::fs::read(another_presentation).unwrap(),
                b"previous presentation"
            );
        }
        for entry in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What a file of samples holds, as its header says.
#[derive(Debug)]
struct Samples {
    channels: usize,
    bits: u16,
    float: bool,
    mask: u32,
    data: Vec<u8>,
}

fn u16_le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_le(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn u32_be(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// The extensible `fmt ` body at `at`: channels, bits, float, mask.
fn fmt_body(b: &[u8], at: usize) -> (usize, u16, bool, u32) {
    assert_eq!(u16_le(b, at), 0xFFFE, "extensible");
    let subtype = u16_le(b, at + 24);
    assert!(subtype == 1 || subtype == 3, "PCM or IEEE float");
    (
        usize::from(u16_le(b, at + 2)),
        u16_le(b, at + 14),
        subtype == 3,
        u32_le(b, at + 20),
    )
}

fn read_wav(b: &[u8]) -> Samples {
    assert_eq!(&b[..4], b"RIFF");
    assert_eq!(&b[8..12], b"WAVE");
    let mut i = 12;
    let mut fmt = None;
    loop {
        let (tag, len) = (&b[i..i + 4], u32_le(b, i + 4) as usize);
        if tag == b"fmt " {
            fmt = Some(fmt_body(b, i + 8));
        }
        if tag == b"data" {
            let (channels, bits, float, mask) = fmt.expect("fmt before data");
            return Samples {
                channels,
                bits,
                float,
                mask,
                data: b[i + 8..i + 8 + len].to_vec(),
            };
        }
        i += 8 + len + (len & 1);
    }
}

/// The GUID of a Wave64 chunk: its FourCC, then twelve bytes of its own.
fn w64_guid(fourcc: &[u8; 4]) -> [u8; 16] {
    let mut g = [0; 16];
    g[..4].copy_from_slice(fourcc);
    g[4..].copy_from_slice(&[
        0xF3, 0xAC, 0xD3, 0x11, 0x8C, 0xD1, 0x00, 0xC0, 0x4F, 0x8E, 0xDB, 0x8A,
    ]);
    g
}

fn read_w64(b: &[u8]) -> Samples {
    assert_eq!(&b[..4], b"riff");
    assert_eq!(
        b[4..16],
        [
            0x2E, 0x91, 0xCF, 0x11, 0xA5, 0xD6, 0x28, 0xDB, 0x04, 0xC1, 0x00, 0x00
        ]
    );
    assert_eq!(u64_le(b, 16), b.len() as u64, "the size of the file");
    assert_eq!(b[24..40], w64_guid(b"wave"));
    let mut i = 40;
    let mut fmt = None;
    loop {
        let (guid, size) = (&b[i..i + 16], u64_le(b, i + 16) as usize);
        if guid == w64_guid(b"fmt ") {
            fmt = Some(fmt_body(b, i + 24));
        }
        if guid == w64_guid(b"data") {
            let (channels, bits, float, mask) = fmt.expect("fmt before data");
            return Samples {
                channels,
                bits,
                float,
                mask,
                data: b[i + 24..i + size].to_vec(),
            };
        }
        i += size.next_multiple_of(8);
    }
}

fn read_caf(b: &[u8]) -> Samples {
    assert_eq!(&b[..8], b"caff\x00\x01\x00\x00");
    let mut i = 8;
    let (mut desc, mut mask) = (None, None);
    loop {
        let tag = &b[i..i + 4];
        let size = i64::from_be_bytes(b[i + 4..i + 12].try_into().unwrap());
        let body = i + 12;
        match tag {
            b"desc" => {
                assert_eq!(&b[body + 8..body + 12], b"lpcm");
                let flags = u32_be(b, body + 12);
                assert_eq!(flags & 2, 2, "little-endian");
                desc = Some((
                    u32_be(b, body + 24) as usize,
                    u32_be(b, body + 28) as u16,
                    flags & 1 == 1,
                ));
            }
            b"chan" => {
                let layout = u32_be(b, body);
                mask = Some(if layout == 1 << 16 {
                    u32_be(b, body + 4)
                } else {
                    // discrete, in order: no channel is named
                    assert_eq!(layout >> 16, 147, "{layout:#x}");
                    0
                });
            }
            b"data" => {
                let (channels, bits, float) = desc.expect("desc first");
                assert!(size > 4, "the size is written when the file closes");
                return Samples {
                    channels,
                    bits,
                    float,
                    mask: mask.expect("a chan chunk"),
                    data: b[body + 4..body + size as usize].to_vec(),
                };
            }
            _ => {}
        }
        i = body + usize::try_from(size).unwrap();
    }
}

fn read(path: &Path) -> Samples {
    let b = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    match path.extension().and_then(|e| e.to_str()) {
        Some("wav") => read_wav(&b),
        Some("w64") => read_w64(&b),
        Some("caf") => read_caf(&b),
        other => panic!("{other:?}"),
    }
}

impl Samples {
    fn bytes(&self) -> usize {
        usize::from(self.bits / 8)
    }

    /// The samples of channel `k`, as bytes.
    fn channel(&self, k: usize) -> Vec<u8> {
        let size = self.bytes();
        self.data
            .chunks_exact(size * self.channels)
            .flat_map(|frame| frame[k * size..(k + 1) * size].to_vec())
            .collect()
    }

    fn ints(&self) -> Vec<i64> {
        assert!(!self.float);
        match self.bits {
            24 => self
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .map(|b| i64::from(i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8))
                .collect(),
            32 => self
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| i64::from(i32::from_le_bytes(*b)))
                .collect(),
            other => panic!("{other}"),
        }
    }

    fn floats(&self) -> Vec<f32> {
        assert!(self.float && self.bits == 32);
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    }
}

/// The files a run says it split its output into, in the order of the
/// channels: the line `split into N mono files: a b c`.
fn split_files(o: &Output) -> Vec<Vec<PathBuf>> {
    stderr(o)
        .lines()
        .filter_map(|l| {
            l.split_once(" mono files: ")
                .or(l.split_once(" mono file: "))
        })
        .map(|(_, files)| files.split(' ').map(PathBuf::from).collect())
        .collect()
}

/// The rule a float becomes an integer of `bits` by, written here apart
/// from the decoder's: scaled by 2^(bits-1), rounded to the nearest with
/// ties to even, clipped to the integers; and whether it was clipped.
fn to_int(v: f32, bits: i32) -> (i64, bool) {
    let scale = 2f64.powi(bits - 1);
    let x = (f64::from(v) * scale).round_ties_even();
    if x >= scale {
        (scale as i64 - 1, true)
    } else if x < -scale {
        (-(scale as i64), true)
    } else {
        (x as i64, false)
    }
}

/// Each mono file of a split output is one channel of the output it splits,
/// with a header of its own (one channel, the sample format, the channel's
/// own speaker bit), named by the label the run prints; and the output named
/// is not made.
#[track_caller]
fn assert_split(whole: &Samples, files: &[PathBuf], labels: &[&str], masks: &[u32]) {
    assert_eq!(files.len(), whole.channels);
    assert_eq!(files.len(), labels.len());
    for (k, file) in files.iter().enumerate() {
        let name = file.file_name().unwrap().to_str().unwrap();
        assert!(
            name.contains(&format!(".{}.", labels[k])),
            "{name} is not of {}",
            labels[k]
        );
        let mono = read(file);
        assert_eq!(mono.channels, 1, "{name}");
        assert_eq!((mono.bits, mono.float), (whole.bits, whole.float), "{name}");
        assert_eq!(mono.mask, masks[k], "{name}");
        assert!(mono.data == whole.channel(k), "{name}: not channel {k}");
    }
}

/// The bits of a full mask, lowest first: the mask of each channel of an
/// output whose mask names every channel.
fn bits_of(mask: u32) -> Vec<u32> {
    (0..32).map(|b| 1 << b).filter(|b| mask & b != 0).collect()
}

/// A TrueHD file: a mono file of each channel, L.wav to Rs.wav, each with
/// its bit of the 5.1 mask, the same 24-bit samples; and named on stderr.
#[test]
fn a_truehd_decode_splits_into_a_file_of_each_channel() {
    let dir = temp("thd");
    let input = fixture("truehd-51-88k.thd");
    let whole = dir.join("whole.wav");
    ok(&oadec(&["decode", s(&input), "-o", s(&whole)]));
    let out = dir.join("film.wav");
    let o = oadec(&["decode", s(&input), "-o", s(&out), "--split-mono"]);
    ok(&o);
    assert!(!out.exists(), "the output named is split, not written");
    let files = split_files(&o);
    assert_eq!(files.len(), 1, "{}", stderr(&o));
    let whole = read(&whole);
    let labels = ["L", "R", "C", "LFE", "Ls", "Rs"];
    assert_eq!(
        files[0],
        labels.map(|l| dir.join(format!("film.{l}.wav"))),
        "named by the labels the summary prints"
    );
    assert!(stderr(&o).contains("channels: L R C LFE Ls Rs"));
    assert_split(&whole, &files[0], &labels, &bits_of(whole.mask));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The object presentation: the bed's LFE with its bit, and each object,
/// obj1 to objN as the summary prints them, with none, since WAVE has no
/// speaker for an object. Headerless samples split alike.
#[test]
fn the_objects_of_presentation_3_split_by_their_names() {
    let dir = temp("objects");
    let input = fixture("authored-scene.mlp");
    for ext in ["wav", "pcm"] {
        let whole = dir.join(format!("whole.{ext}"));
        let fmt = ["--format", ext];
        ok(&oadec(
            &[&["decode", s(&input), "-p", "3", "-o", s(&whole)][..], &fmt].concat(),
        ));
        let out = dir.join(format!("scene.{ext}"));
        let o = oadec(
            &[
                &[
                    "decode",
                    s(&input),
                    "-p",
                    "3",
                    "-o",
                    s(&out),
                    "--split-mono",
                ][..],
                &fmt,
            ]
            .concat(),
        );
        ok(&o);
        let files = split_files(&o).remove(0);
        let mut labels = vec!["LFE".to_string()];
        labels.extend((1..files.len()).map(|k| format!("obj{k}")));
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        if ext == "wav" {
            let whole = read(&whole);
            assert_eq!(whole.channels, 12);
            let mut masks = vec![0x8];
            masks.resize(12, 0);
            assert_split(&whole, &files, &labels, &masks);
        } else {
            // headerless: each file is every third byte triple of the whole
            let all = std::fs::read(&whole).unwrap();
            let n = files.len();
            for (k, file) in files.iter().enumerate() {
                assert!(file.ends_with(format!("scene.{}.pcm", labels[k])));
                let mono = std::fs::read(file).unwrap();
                let want: Vec<u8> = all
                    .chunks_exact(3 * n)
                    .flat_map(|f| f[3 * k..3 * k + 3].to_vec())
                    .collect();
                assert!(mono == want, "{}", file.display());
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The objects of presentation 3 read as they arrive (`--json`): the same
/// files, the LFE with its bit and the objects with none.
#[test]
fn the_objects_split_alike_when_read_as_they_arrive() {
    let dir = temp("objects-streamed");
    let input = fixture("authored-scene.mlp");
    let whole = dir.join("whole.wav");
    ok(&oadec(&["decode", s(&input), "-p", "3", "-o", s(&whole)]));
    let whole = read(&whole);
    let out = dir.join("scene.wav");
    let o = oadec(&[
        "decode",
        s(&input),
        "-p",
        "3",
        "-o",
        s(&out),
        "--split-mono",
        "--json",
    ]);
    ok(&o);
    let files = split_files(&o).remove(0);
    let mut labels = vec!["LFE".to_string()];
    labels.extend((1..files.len()).map(|k| format!("obj{k}")));
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let mut masks = vec![0x8];
    masks.resize(12, 0);
    assert_split(&whole, &files, &labels, &masks);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Samples to standard output are converted as they go out, and the WAVE
/// header says the format written.
#[test]
fn standard_output_takes_the_sample_format_asked_for() {
    let dir = temp("stdout");
    let input = fixture("truehd-51-88k.thd");
    let whole = dir.join("d.wav");
    ok(&oadec(&["decode", s(&input), "-o", s(&whole)]));
    let ints = read(&whole).ints();
    let o = oadec(&[
        "decode",
        s(&input),
        "-o",
        "-",
        "--format",
        "pcm",
        "--sample-format",
        "s32",
    ]);
    ok(&o);
    let got: Vec<i64> = o
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i64::from(i32::from_le_bytes(*b)))
        .collect();
    assert_eq!(got, ints.iter().map(|v| v * 256).collect::<Vec<_>>());
    let o = oadec(&["decode", s(&input), "-o", "-", "--sample-format", "f32"]);
    ok(&o);
    // the stream header: RIFF and data of unknown length, an extensible fmt,
    // and for floats a fact chunk whose count is unknown too
    let b = &o.stdout;
    let (_, bits, float, _) = fmt_body(b, 20);
    assert_eq!((bits, float), (32, true));
    assert_eq!(&b[60..64], b"fact");
    assert_eq!(u32_le(b, 64), 4);
    assert_eq!(u32_le(b, 68), u32::MAX);
    assert_eq!(&b[72..76], b"data");
    let floats: Vec<f64> = b[80..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|x| f64::from(f32::from_le_bytes(*x)))
        .collect();
    assert_eq!(
        floats,
        ints.iter()
            .map(|&v| v as f64 / 8_388_608.0)
            .collect::<Vec<_>>()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An E-AC-3 file, to Wave64, and the same stream read as it arrives
/// (`--json`), to CAF: a mono file of each channel, 32-bit floats, named by
/// the labels of the programme, the report listing the files as its parts.
#[test]
fn an_eac3_decode_splits_to_every_container() {
    let dir = temp("eac3");
    let input = eac3_fixture("eac3-71-tones.ec3");
    let whole = dir.join("whole.wav");
    ok(&oadec(&["decode", s(&input), "-o", s(&whole)]));
    let whole = read(&whole);
    assert!(whole.float);
    let labels = ["L", "R", "C", "LFE", "Lrs", "Rrs", "Ls", "Rs"];
    let masks = bits_of(whole.mask);
    // the decode of a file
    let out = dir.join("tones.w64");
    let o = oadec(&[
        "decode",
        s(&input),
        "-o",
        s(&out),
        "--split-mono",
        "--format",
        "w64",
    ]);
    ok(&o);
    let files = split_files(&o).remove(0);
    assert_split(&whole, &files, &labels, &masks);
    // read as it arrives, with a report
    let out = dir.join("tones.caf");
    let o = oadec(&[
        "decode",
        s(&input),
        "-o",
        s(&out),
        "--split-mono",
        "--format",
        "caf",
        "--json",
    ]);
    ok(&o);
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["split_mono"], true);
    assert_eq!(report["output"]["format"], "caf");
    let parts: Vec<PathBuf> = report["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| PathBuf::from(p.as_str().unwrap()))
        .collect();
    assert_eq!(parts, split_files(&o).remove(0));
    assert_split(&whole, &parts, &labels, &masks);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every presentation, and every programme: each member's file is split as
/// the decode of it alone would split it.
#[test]
fn every_member_splits_its_own_file() {
    let dir = temp("every");
    let input = fixture("truehd-51-88k.thd");
    let whole = dir.join("w.wav");
    ok(&oadec(&["decode", s(&input), "-p", "all", "-o", s(&whole)]));
    let out = dir.join("m.wav");
    let o = oadec(&[
        "decode",
        s(&input),
        "-p",
        "all",
        "-o",
        s(&out),
        "--split-mono",
    ]);
    ok(&o);
    let members = split_files(&o);
    assert!(!members.is_empty());
    for files in &members {
        let first = files[0].file_name().unwrap().to_str().unwrap();
        // m.pN.L.wav is of w.pN.wav
        let p = first.split('.').nth(1).unwrap();
        let w = read(&dir.join(format!("w.{p}.wav")));
        // every presentation begins with the front left
        assert!(first.ends_with(".L.wav"), "{first}");
        for (k, file) in files.iter().enumerate() {
            assert!(read(file).data == w.channel(k), "{}", file.display());
        }
    }
    // every programme of an E-AC-3 stream, with a report
    let input = eac3_fixture("eac3-71-tones.ec3");
    let out = dir.join("g.wav");
    let o = oadec(&[
        "decode",
        s(&input),
        "--programme",
        "all",
        "-o",
        s(&out),
        "--split-mono",
        "--json",
    ]);
    ok(&o);
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let parts = report["programmes"][0]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 8);
    assert!(parts[0].as_str().unwrap().ends_with("g.g0.L.wav"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A render to 9.1.6, a layout whose mask is 0 because the top middle and
/// wide pairs have no speaker bit: the file of each loudspeaker carries its
/// own bit, those four none, and the samples are the render's.
#[test]
fn a_render_splits_with_the_bit_of_each_loudspeaker() {
    let dir = temp("render");
    let input = fixture("authored-scene.ec3");
    let whole = dir.join("r.wav");
    ok(&oadec(&[
        "decode",
        s(&input),
        "--render",
        "9.1.6",
        "-o",
        s(&whole),
    ]));
    let whole = read(&whole);
    assert_eq!((whole.channels, whole.mask), (16, 0));
    let out = dir.join("s.wav");
    let o = oadec(&[
        "decode",
        s(&input),
        "--render",
        "9.1.6",
        "-o",
        s(&out),
        "--split-mono",
    ]);
    ok(&o);
    let labels = [
        "L", "R", "C", "LFE", "Lrs", "Rrs", "Lss", "Rss", "Ltf", "Rtf", "Ltb", "Rtb", "Ltm", "Rtm",
        "Lw", "Rw",
    ];
    let masks: Vec<u32> = labels
        .iter()
        .map(|l| match *l {
            "L" => 0x1,
            "R" => 0x2,
            "C" => 0x4,
            "LFE" => 0x8,
            "Lrs" => 0x10,
            "Rrs" => 0x20,
            "Lss" => 0x200,
            "Rss" => 0x400,
            "Ltf" => 0x1000,
            "Rtf" => 0x4000,
            "Ltb" => 0x8000,
            "Rtb" => 0x2_0000,
            _ => 0,
        })
        .collect();
    let files = split_files(&o).remove(0);
    assert_split(&whole, &files, &labels, &masks);
    assert!(
        stderr(&o).contains("writing an unassigned mask in their files"),
        "{}",
        stderr(&o)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// TrueHD's 24-bit integers become 32-bit integers and floats exactly:
/// shifted by eight bits, and divided by 2^23; asking for s24 writes the
/// file the default writes. The WAVE header says the format.
#[test]
fn the_help_names_every_sample_output() {
    let help = oadec(&["decode", "--help"]);
    ok(&help);
    let said = String::from_utf8_lossy(&help.stdout);
    for words in [
        "PCM/WAV/CAF/W64: channel order of the samples",
        "PCM/WAV/CAF/W64: what to do when the channels",
        "DAMF/ADM: the object output of a TrueHD stream takes split alone",
        "A sample output (PCM, WAVE, CAF, Wave64) needs no policy",
        "AC-3/E-AC-3 to samples, EXPERIMENTAL",
    ] {
        assert!(said.contains(words), "{words}");
    }
    for words in ["PCM/WAV:", "A PCM or WAVE output", "to wav or pcm"] {
        assert!(!said.contains(words), "{words}");
    }
    let words = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains(
        "An existing output stays intact if the input cannot be opened or contains no usable stream."
    ));
}

#[test]
fn truehd_integers_widen_exactly() {
    let dir = temp("widen");
    let input = fixture("truehd-51-88k.thd");
    let whole = dir.join("d.wav");
    ok(&oadec(&["decode", s(&input), "-o", s(&whole)]));
    let d = read(&whole);
    let ints = d.ints();
    let s24 = dir.join("s24.wav");
    ok(&oadec(&[
        "decode",
        s(&input),
        "-o",
        s(&s24),
        "--sample-format",
        "s24",
    ]));
    assert!(std::fs::read(&s24).unwrap() == std::fs::read(&whole).unwrap());
    let s32 = dir.join("s32.wav");
    let o = oadec(&["decode", s(&input), "-o", s(&s32), "--sample-format", "s32"]);
    ok(&o);
    assert!(!stderr(&o).contains("clipped to"), "integers never clip");
    let w = read(&s32);
    assert_eq!((w.bits, w.float, w.mask), (32, false, d.mask));
    assert_eq!(w.ints(), ints.iter().map(|v| v * 256).collect::<Vec<_>>());
    let f32 = dir.join("f32.wav");
    ok(&oadec(&[
        "decode",
        s(&input),
        "-o",
        s(&f32),
        "--sample-format",
        "f32",
    ]));
    let w = read(&f32);
    assert_eq!((w.bits, w.float, w.mask), (32, true, d.mask));
    let floats = w.floats();
    for (f, i) in floats.iter().zip(&ints) {
        assert_eq!(f64::from(*f) * 8_388_608.0, *i as f64);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// E-AC-3's floats become integers by the one rule, sample for sample, in
/// the file and read as it arrives; what is clipped is counted, said on
/// stderr with the gain that avoids it, and given in the report; f32 writes
/// the default file.
#[test]
fn eac3_floats_become_integers_by_the_rule() {
    let dir = temp("narrow");
    let input = eac3_fixture("eac3-71-tones.ec3");
    let whole = dir.join("d.wav");
    ok(&oadec(&["decode", s(&input), "-o", s(&whole)]));
    let floats = read(&whole).floats();
    let f32 = dir.join("f.wav");
    ok(&oadec(&[
        "decode",
        s(&input),
        "-o",
        s(&f32),
        "--sample-format",
        "f32",
    ]));
    assert!(std::fs::read(&f32).unwrap() == std::fs::read(&whole).unwrap());
    for (name, bits) in [("s24", 24), ("s32", 32)] {
        let want: Vec<(i64, bool)> = floats.iter().map(|&v| to_int(v, bits)).collect();
        let clipped = want.iter().filter(|w| w.1).count();
        for streamed in [false, true] {
            let out = dir.join(format!("{name}-{streamed}.wav"));
            let mut args = vec!["decode", s(&input), "-o", s(&out), "--sample-format", name];
            if streamed {
                args.push("--json");
            }
            let o = oadec(&args);
            ok(&o);
            let w = read(&out);
            assert_eq!((w.bits, w.float), (bits as u16, false));
            assert_eq!(
                w.ints(),
                want.iter().map(|w| w.0).collect::<Vec<_>>(),
                "{name}"
            );
            let said = stderr(&o);
            assert_eq!(
                said.contains(&format!("warning: {clipped} sample")),
                clipped > 0,
                "{said}"
            );
            if streamed {
                let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
                assert_eq!(report["output"]["sample"], format!("{name}le"));
                // the samples always; the peak where there is one; a gain
                // only where something was clipped
                let c = &report["clipped"];
                assert_eq!(c["samples"], clipped);
                let peak = floats.iter().fold(0f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.0);
                let dbfs = c["peak_dbfs"].as_f64().unwrap();
                assert!((dbfs - 20.0 * f64::from(peak).log10()).abs() < 1e-9, "{c}");
                assert_eq!(c["gain_db"].is_null(), clipped == 0, "{c}");
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A render to integers: the float render by the rule, and never a clipped
/// sample unsaid (K45).
#[test]
fn an_integer_render_is_the_float_render_by_the_rule() {
    let dir = temp("render-int");
    let input = fixture("authored-scene.mlp");
    let whole = dir.join("f.wav");
    ok(&oadec(&[
        "decode",
        s(&input),
        "--render",
        "7.1.4",
        "-o",
        s(&whole),
    ]));
    let floats = read(&whole).floats();
    let want: Vec<(i64, bool)> = floats.iter().map(|&v| to_int(v, 32)).collect();
    let clipped = want.iter().filter(|w| w.1).count();
    let out = dir.join("i.caf");
    let o = oadec(&[
        "decode",
        s(&input),
        "--render",
        "7.1.4",
        "-o",
        s(&out),
        "--format",
        "caf",
        "--sample-format",
        "s32",
    ]);
    ok(&o);
    let w = read(&out);
    assert_eq!((w.bits, w.float, w.mask), (32, false, 0x2D63F));
    assert_eq!(w.ints(), want.iter().map(|w| w.0).collect::<Vec<_>>());
    assert_eq!(
        stderr(&o).contains(&format!("warning: {clipped} sample")),
        clipped > 0,
        "{}",
        stderr(&o)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// CAF and Wave64 hold the samples headerless output holds, with the
/// channels and the mask the WAVE file states, for integers and floats.
#[test]
fn caf_and_wave64_hold_the_samples_of_pcm() {
    let dir = temp("containers");
    for (input, format) in [
        (fixture("truehd-51-88k.thd"), None),
        (eac3_fixture("eac3-71-tones.ec3"), None),
        (fixture("authored-scene.mlp"), Some("s32")),
    ] {
        let mut extra = Vec::new();
        if let Some(f) = format {
            extra.extend(["--sample-format", f]);
        }
        let pcm = dir.join("x.pcm");
        ok(&oadec(
            &[
                &["decode", s(&input), "--format", "pcm", "-o", s(&pcm)][..],
                &extra,
            ]
            .concat(),
        ));
        let wav = dir.join("x.wav");
        ok(&oadec(
            &[&["decode", s(&input), "-o", s(&wav)][..], &extra].concat(),
        ));
        let wav = read(&wav);
        let raw = std::fs::read(&pcm).unwrap();
        assert!(wav.data == raw);
        for ext in ["caf", "w64"] {
            let out = dir.join(format!("x.{ext}"));
            ok(&oadec(
                &[
                    &["decode", s(&input), "--format", ext, "-o", s(&out)][..],
                    &extra,
                ]
                .concat(),
            ));
            let got = read(&out);
            assert_eq!(
                (got.channels, got.bits, got.float, got.mask),
                (wav.channels, wav.bits, wav.float, wav.mask),
                "{ext} of {}",
                input.display()
            );
            assert!(got.data == raw, "{ext} of {}", input.display());
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The warning of presentation 3, whose objects WAVE has no bit for.
const OBJECTS: &str = "WAVE has no channel mask bit for obj1, obj2, obj3, obj4, obj5, obj6, \
                       obj7, obj8, obj9, obj10, obj11; writing an unassigned mask";

/// The warning of presentation 2 written in the order of the stream.
const ORDER: &str = "the channels are not written in WAVE channel mask order (--order stream); \
                     writing an unassigned mask";

/// The warning of the E-AC-3 programme with the wide pair ([`wide_eac3`]).
const WIDE: &str = "WAVE has no channel mask bit for Lw, Rw; writing an unassigned mask";

/// What a run said on stderr, word for word: the speed, which no two runs
/// share, left out, and the folder of the output taken off its files.
fn said(o: &Output, dir: &Path) -> String {
    let folder = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
    stderr(o)
        .lines()
        .filter(|l| !l.starts_with("speed: "))
        .map(|l| format!("{}\n", l.replace(&folder, "")))
        .collect()
}

/// The warnings a run gave, in order.
fn warnings(o: &Output) -> Vec<String> {
    stderr(o)
        .lines()
        .filter(|l| l.starts_with("warning: "))
        .map(str::to_string)
        .collect()
}

/// The 7.1 E-AC-3 fixture with the wide pair where its dependent substream
/// carried the rear surrounds (`chanmap` 0x1820: Ls Rs Lw Rw), the checksums
/// made good again, written into `dir`: a programme with two channels WAVE
/// has no speaker bit for.
fn wide_eac3(dir: &Path) -> PathBuf {
    use oadec_eac3::{Bsi, FrameHeader, StreamType};
    const CHANMAP: u16 = 0x1820;
    let bit = |b: &[u8], n: usize| (b[n / 8] >> (7 - n % 8)) & 1 == 1;
    let stream = std::fs::read(eac3_fixture("eac3-71-tones.ec3")).unwrap();
    let mut wide = Vec::with_capacity(stream.len());
    let mut at = 0;
    while at < stream.len() {
        let header = FrameHeader::parse(&stream[at..]).expect("a whole stream of frames");
        let mut bytes = stream[at..at + header.frame_bytes].to_vec();
        at += header.frame_bytes;
        if header.stream_type == StreamType::Dependent {
            // syncinfo and bsi up to dialnorm take 50 bits; then compre and
            // compr, and chanmape, which this fixture sets
            let mut k = 51 + if bit(&bytes, 50) { 8 } else { 0 };
            assert!(bit(&bytes, k), "chanmape");
            k += 1;
            for n in 0..16 {
                let (byte, mask) = ((k + n) / 8, 0x80u8 >> ((k + n) % 8));
                if CHANMAP & (0x8000 >> n) == 0 {
                    bytes[byte] &= !mask;
                } else {
                    bytes[byte] |= mask;
                }
            }
            oadec_eac3::repair::fix_crcs(&mut bytes).expect("a whole frame");
            let bsi = Bsi::parse(&bytes, &header).expect("the bsi");
            assert_eq!(bsi.chanmap, Some(CHANMAP));
        }
        wide.extend_from_slice(&bytes);
    }
    let path = dir.join("wide.ec3");
    std::fs::write(&path, wide).unwrap();
    path
}

/// Without `--split-mono` a decode says what it always said, to the byte:
/// the warning of a mask of 0 for the objects of presentation 3, for the
/// order of `--order stream` and for an E-AC-3 programme with the wide pair,
/// on every path that warns of one: a file, every presentation and
/// programme, the decode read as it arrives, each container that states
/// its channels. Headerless samples state no channel and carry no mask, so
/// a decode to them warns of none, E-AC-3 as TrueHD always did.
#[test]
fn without_split_mono_the_mask_warnings_are_what_they_were() {
    let dir = temp("said-whole");
    let mlp = fixture("authored-scene.mlp");
    let wide = wide_eac3(&dir);
    let (mlp, wide) = (s(&mlp), s(&wide));
    let wav = dir.join("a.wav");
    let (caf, pcm) = (dir.join("a.caf"), dir.join("a.pcm"));
    // a file, and every presentation: all they say
    let o = oadec(&["decode", mlp, "-p", "3", "-o", s(&wav)]);
    ok(&o);
    assert_eq!(
        said(&o, &dir),
        format!(
            "warning: {OBJECTS}\n\
             decoded 2400 access units, 96000 samples x 12 channels (0:00:02.000), 0 dropped \
             duplicates\n\
             lossless checks: 21 performed, 0 failed; max_bits violations: 0; segment \
             problems: 0\n\
             channels: LFE obj1 obj2 obj3 obj4 obj5 obj6 obj7 obj8 obj9 obj10 obj11\n\
             done\n"
        )
    );
    let o = oadec(&[
        "decode",
        mlp,
        "-p",
        "all",
        "--order",
        "stream",
        "-o",
        s(&wav),
    ]);
    ok(&o);
    let mut want =
        format!("warning: presentation 2: {ORDER}\nwarning: presentation 3: {OBJECTS}\n");
    for (p, channels, labels) in [
        (0, 2, "L R"),
        (1, 6, "L R C LFE Ls Rs"),
        (2, 8, "L R C LFE Ls Rs Lb Rb"),
        (
            3,
            12,
            "LFE obj1 obj2 obj3 obj4 obj5 obj6 obj7 obj8 obj9 obj10 obj11",
        ),
    ] {
        want += &format!(
            "presentation {p}: a.p{p}.wav\n\
             decoded 2400 access units, 96000 samples x {channels} channels (0:00:02.000), 0 \
             dropped duplicates\n\
             lossless checks: 21 performed, 0 failed; max_bits violations: 0; segment \
             problems: 0\n\
             channels: {labels}\n"
        );
    }
    want += "done\n";
    assert_eq!(said(&o, &dir), want);
    // the other paths: their warnings, word for word
    let objects = vec![format!("warning: {OBJECTS}")];
    let order = vec![format!("warning: {ORDER}")];
    let every = vec![
        format!("warning: presentation 2: {ORDER}"),
        format!("warning: presentation 3: {OBJECTS}"),
    ];
    let wide_said = vec![format!("warning: {WIDE}")];
    let no_warning: Vec<String> = Vec::new();
    for (input, args, out, want) in [
        (mlp, &["-p", "3", "--json"][..], &wav, &objects),
        (mlp, &["-p", "3", "--format", "caf"], &caf, &objects),
        (mlp, &["-p", "2", "--order", "stream"], &wav, &order),
        (
            mlp,
            &["-p", "2", "--order", "stream", "--json"],
            &wav,
            &order,
        ),
        (
            mlp,
            &["-p", "all", "--order", "stream", "--json"],
            &wav,
            &every,
        ),
        (wide, &[], &wav, &wide_said),
        (wide, &["--json"], &wav, &wide_said),
        (wide, &["--format", "pcm"], &pcm, &no_warning),
        (wide, &["--format", "pcm", "--json"], &pcm, &no_warning),
        (
            wide,
            &["--programme", "all", "--format", "pcm"],
            &pcm,
            &no_warning,
        ),
        (mlp, &["-p", "3", "--format", "pcm"], &pcm, &no_warning),
        (
            wide,
            &["--programme", "all", "--json"],
            &wav,
            &vec![format!("warning: programme 0: {WIDE}")],
        ),
    ] {
        let o = oadec(&[&["decode", input, "-o", s(out)][..], args].concat());
        ok(&o);
        assert_eq!(&warnings(&o), want, "{args:?}: {}", stderr(&o));
    }
    // the same stream read as it arrives: the WAVE warns, headerless samples
    // do not
    let bytes = std::fs::read(wide).unwrap();
    for (args, out, want) in [
        (&[][..], &wav, &wide_said),
        (&["--format", "pcm"][..], &pcm, &no_warning),
    ] {
        let o = oadec_fed(&[&["decode", "-", "-o", s(out)][..], args].concat(), &bytes);
        ok(&o);
        assert_eq!(&warnings(&o), want, "stdin {args:?}: {}", stderr(&o));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// With `--split-mono` the warning is of the files. A mono file carries its
/// channel's own bit, so one that has it is warned of nothing, whatever the
/// mask of the whole would have been (`--order stream`); the channels WAVE
/// has no bit for are named, their files carrying an unassigned mask, in the
/// words of the render's note. Headerless files state no channel and are
/// warned of nothing.
#[test]
fn a_split_output_is_warned_of_the_files_without_a_bit() {
    let dir = temp("said-split");
    let mlp = fixture("authored-scene.mlp");
    let wide = wide_eac3(&dir);
    let (mlp, wide) = (s(&mlp), s(&wide));
    let wav = dir.join("a.wav");
    let (caf, w64, pcm) = (dir.join("a.caf"), dir.join("a.w64"), dir.join("a.pcm"));
    let in_their_files = |w: &str| format!("{w} in their files");
    let objects = vec![format!("warning: {}", in_their_files(OBJECTS))];
    let every = vec![format!(
        "warning: presentation 3: {}",
        in_their_files(OBJECTS)
    )];
    let wide_said = vec![format!("warning: {}", in_their_files(WIDE))];
    let none: Vec<String> = Vec::new();
    for (input, args, out, want) in [
        (mlp, &["-p", "3"][..], &wav, &objects),
        (mlp, &["-p", "3", "--json"], &wav, &objects),
        (mlp, &["-p", "3", "--format", "caf"], &caf, &objects),
        (mlp, &["-p", "3", "--format", "pcm"], &pcm, &none),
        (mlp, &["-p", "3", "--format", "pcm", "--json"], &pcm, &none),
        (mlp, &["-p", "2", "--order", "stream"], &wav, &none),
        (
            mlp,
            &["-p", "2", "--order", "stream", "--json"],
            &wav,
            &none,
        ),
        (mlp, &["-p", "all", "--order", "stream"], &wav, &every),
        (
            mlp,
            &["-p", "all", "--order", "stream", "--json"],
            &wav,
            &every,
        ),
        (wide, &[], &wav, &wide_said),
        (wide, &["--json"], &wav, &wide_said),
        (wide, &["--format", "w64"], &w64, &wide_said),
        (wide, &["--format", "pcm"], &pcm, &none),
        (wide, &["--format", "pcm", "--json"], &pcm, &none),
        (
            wide,
            &["--programme", "all", "--json"],
            &wav,
            &vec![format!("warning: programme 0: {}", in_their_files(WIDE))],
        ),
    ] {
        let o = oadec(&[&["decode", input, "-o", s(out), "--split-mono"][..], args].concat());
        ok(&o);
        assert_eq!(&warnings(&o), want, "{args:?}: {}", stderr(&o));
        if out == &pcm {
            continue;
        }
        // what is said is what the files carry: no bit in a file named, its
        // own in every other
        for file in split_files(&o).concat() {
            let name = file.file_name().unwrap().to_str().unwrap();
            let label = name.rsplit('.').nth(1).unwrap();
            let named = want.iter().any(|w| {
                w.split_once(" for ")
                    .and_then(|(_, rest)| rest.split_once(';'))
                    .is_some_and(|(unnamed, _)| unnamed.split(", ").any(|u| u == label))
            });
            let mask = read(&file).mask;
            assert_eq!(mask == 0, named, "{name}: mask {mask:#x}");
            assert!(mask.count_ones() <= 1, "{name}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A split output whose file of a channel cannot be made leaves none of
/// the files it made before it, which hold nothing yet: on a TrueHD and an
/// E-AC-3 file, read as it arrives, and in a render. What stood in the way
/// is left as it was.
#[test]
fn a_split_output_that_cannot_make_a_file_leaves_none() {
    let dir = temp("split-fails");
    let thd = fixture("truehd-51-88k.thd");
    let ec3 = eac3_fixture("eac3-71-tones.ec3");
    let scene = fixture("authored-scene.ec3");
    for (case, input, extra, blocked) in [
        ("thd", &thd, &[][..], "C"),
        ("thd-json", &thd, &["--json"][..], "C"),
        ("ec3", &ec3, &[][..], "LFE"),
        ("render", &scene, &["--render", "2.0"][..], "R"),
    ] {
        let out = dir.join(format!("{case}.wav"));
        let wall = dir.join(format!("{case}.{blocked}.wav"));
        std::fs::create_dir_all(wall.join("inside")).unwrap();
        let o = oadec(
            &[
                &["decode", s(input), "-o", s(&out), "--split-mono"][..],
                extra,
            ]
            .concat(),
        );
        assert_eq!(o.status.code(), Some(2), "{case}: {}", stderr(&o));
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{case}.")))
            .collect();
        assert_eq!(
            left,
            [format!("{case}.{blocked}.wav")],
            "{case}: {}",
            stderr(&o)
        );
        assert!(wall.join("inside").is_dir(), "{case}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The names in `dir` that begin with `prefix`, sorted.
fn names_in(dir: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect();
    names.sort();
    names
}

/// A write that fails takes back every file of what it ends (exit 2): here
/// the file of a member, of a part or of the set cannot be made, its name
/// being a directory, which stands as it was. Every presentation (`-p all`):
/// the files of the others, made and written, go with it, from a file and
/// from a pipe alike, since without a report a pipe is read whole first.
/// Read as it arrives (`--json`, from a file or a pipe), each presentation
/// is a decode of its own, and only the one that failed goes. A DAMF set
/// goes whole.
#[test]
fn a_failed_write_takes_back_the_files_of_what_it_ends() {
    let dir = temp("write-fails");
    let thd = fixture("truehd-51-88k.thd");
    let o = oadec(&[
        "decode",
        s(&thd),
        "-p",
        "all",
        "-o",
        s(&dir.join("all.wav")),
    ]);
    ok(&o);
    let all = names_in(&dir, "all.");
    assert!(all.len() >= 2, "{all:?}");
    let last = all.last().unwrap().replacen("all.", "", 1);
    let bytes = std::fs::read(&thd).unwrap();
    for (case, extra, kept, piped) in [
        ("every", &[][..], 0, false),
        ("streamed", &["--json"][..], 1, false),
        ("piped", &[][..], 0, true),
        ("pipedjson", &["--json"][..], 1, true),
    ] {
        let wall = dir.join(format!("{case}.{last}"));
        std::fs::create_dir_all(wall.join("inside")).unwrap();
        let out = dir.join(format!("{case}.wav"));
        let input = if piped { "-" } else { s(&thd) };
        let args = [&["decode", input, "-p", "all", "-o", s(&out)][..], extra].concat();
        let o = if piped {
            oadec_fed(&args, &bytes)
        } else {
            oadec(&args)
        };
        assert_eq!(o.status.code(), Some(2), "{case}: {}", stderr(&o));
        let left = names_in(&dir, &format!("{case}."));
        assert_eq!(
            left.len(),
            1 + kept * (all.len() - 1),
            "{case}: {left:?} {}",
            stderr(&o)
        );
        assert!(left.contains(&format!("{case}.{last}")), "{case}");
        assert!(wall.join("inside").is_dir(), "{case}");
    }
    // the objects of the scene as a DAMF set: the audio file cannot be made
    let scene = fixture("authored-scene.ec3");
    std::fs::create_dir_all(dir.join("set.atmos.audio").join("inside")).unwrap();
    let o = oadec(&[
        "decode",
        s(&scene),
        "--format",
        "damf",
        "-o",
        s(&dir.join("set")),
    ]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert_eq!(names_in(&dir, "set."), ["set.atmos.audio"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A write that fails once the file is made names the file in the line of
/// its error, as a file that cannot be made is named (exit 2): the one file,
/// and of `--split-mono` the file of the channel that failed. The build of
/// the tests makes a file whose name holds `fails-to-write` fail to write.
#[test]
fn r11_p9_a_failed_write_names_its_file() {
    let dir = temp("write-named");
    let thd = fixture("truehd-51-88k.thd");
    for (case, out, extra, failing) in [
        (
            "one",
            "one.fails-to-write.wav",
            &[][..],
            "one.fails-to-write.wav",
        ),
        (
            "mono",
            "mono.fails-to-write.wav",
            &["--split-mono"][..],
            "mono.fails-to-write.L.wav",
        ),
    ] {
        let o = oadec(&[&["decode", s(&thd), "-o", s(&dir.join(out))][..], extra].concat());
        assert_eq!(o.status.code(), Some(2), "{case}: {}", stderr(&o));
        let said = stderr(&o);
        let line = said
            .lines()
            .find(|l| l.starts_with("error: "))
            .unwrap_or_else(|| panic!("{case}: {said}"));
        let want = format!("writing {}: ", dir.join(failing).display());
        assert!(line.contains(&want), "{case}: {line}");
        assert!(names_in(&dir, &format!("{case}.")).is_empty(), "{case}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A run that fails leaves a file of an earlier one that another program
/// holds open without letting it be deleted, and has nothing to say of it;
/// the run exits 2 as it would.
#[cfg(windows)]
#[test]
fn a_file_that_is_held_is_left_by_a_run_that_fails() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let dir = temp("not-taken-back");
    let thd = fixture("truehd-51-88k.thd");
    let o = oadec(&[
        "decode",
        s(&thd),
        "-p",
        "all",
        "-o",
        s(&dir.join("all.wav")),
    ]);
    ok(&o);
    let all = names_in(&dir, "all.");
    assert!(all.len() >= 2, "{all:?}");
    let first = dir.join(all[0].replacen("all.", "held.", 1));
    let last = all.last().unwrap().replacen("all.", "held.", 1);
    std::fs::create_dir_all(dir.join(&last).join("inside")).unwrap();
    // read and write shared, not delete
    std::fs::write(&first, b"an earlier output").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&first)
        .unwrap();
    let o = oadec(&[
        "decode",
        s(&thd),
        "-p",
        "all",
        "-o",
        s(&dir.join("held.wav")),
    ]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let said = stderr(&o);
    assert!(!said.contains("could not be taken back"), "{said}");
    assert_eq!(std::fs::read(&first).unwrap(), b"an earlier output");
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What cannot be done is refused before anything is written (exit 2): a
/// file of each channel, CAF and Wave64 to standard output; the forms of
/// samples with an object output.
#[test]
fn what_the_forms_cannot_do_is_refused() {
    let dir = temp("refused");
    let input = fixture("truehd-51-88k.thd");
    let thd = s(&input);
    let out = dir.join("o.wav");
    let o = s(&out);
    for (args, words) in [
        (
            vec!["decode", thd, "-o", "-", "--split-mono"],
            "--split-mono writes a file of each channel",
        ),
        (
            vec!["decode", thd, "-o", "-", "--format", "caf"],
            "--format caf cannot be written to standard output",
        ),
        (
            vec!["decode", thd, "-o", "-", "--format", "w64"],
            "--format w64 cannot be written to standard output",
        ),
        (
            vec!["decode", thd, "-o", o, "--format", "damf", "--split-mono"],
            "--sample-format and --split-mono shape a decode to samples",
        ),
        (
            vec![
                "decode",
                thd,
                "-o",
                o,
                "--format",
                "adm",
                "--sample-format",
                "s32",
            ],
            "--sample-format and --split-mono shape a decode to samples",
        ),
        (
            vec!["decode", thd, "-o", o, "--sample-format", "s16"],
            "invalid value 's16'",
        ),
    ] {
        refused(&oadec(&args), words);
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "nothing written"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `oadec` with `input` on its standard input, as a pipe gives it.
fn oadec_fed(args: &[&str], input: &[u8]) -> Output {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let feed = std::thread::spawn(move || {
        // a run that refuses before it reads closes the pipe: not a failure
        let _ = stdin.write_all(&input);
    });
    let o = child.wait_with_output().expect("wait for oadec");
    feed.join().unwrap();
    o
}

/// An HRIR set of one direction, one tap an ear at half the level, in
/// oadec's format (`docs/render.md`): every loudspeaker of the virtual 7.1.4
/// takes it, which is all a binaural render needs to run.
fn one_direction_hrir(dir: &Path) -> PathBuf {
    let taps = 4;
    let mut samples = vec![0f32; taps * 2];
    samples[..2].fill(0.5);
    hrir::write(dir, "one", 48_000, taps, &[[0.0, 0.0, 1.5]], &samples)
}

/// Round 10 (2b): the forms of a sample output with what a render takes.
/// Every target, trimmed (5.1, 2.0, of a TrueHD stream that carries trims)
/// or not (7.1.4, binaural), of TrueHD and of E-AC-3 JOC under a
/// `--joc-compat`, read from a file and from standard input (which a render
/// reads once, as it arrives, since round 11), writes the samples of its
/// default render: CAF the floats
/// as they are, a split Wave64 file of 24-bit integers and headerless 32-bit
/// integers by the one rule. Standard output and `--all-events` are refused
/// with every form, before anything is written, as they are without one.
#[test]
fn a_render_takes_every_form_from_every_input() {
    let dir = temp("render-forms");
    let hrir = one_direction_hrir(&dir);
    let thd = fixture("trims/authored-scene-trims.thd");
    let ec3 = fixture("authored-scene.ec3");
    for (input, extra) in [
        (&thd, &[][..]),
        (&ec3, &["--joc-compat", "dolby-unmuted"][..]),
    ] {
        let bytes = std::fs::read(input).unwrap();
        for target in ["7.1.4", "5.1", "2.0", "binaural"] {
            let case = format!("{} {target}", input.display());
            let mut asked = vec!["--render", target];
            if target == "binaural" {
                asked.extend(["--hrir", s(&hrir)]);
            }
            asked.extend(extra);
            let run = |file: &str, out: &Path, form: &[&str]| {
                let args = [&["decode", file, "-o", s(out)][..], &asked, form].concat();
                if file == "-" {
                    oadec_fed(&args, &bytes)
                } else {
                    oadec(&args)
                }
            };
            let reference = dir.join("ref.wav");
            ok(&run(s(input), &reference, &[]));
            let whole = read(&reference);
            assert_eq!((whole.bits, whole.float), (32, true), "{case}");
            let floats = whole.floats();

            let caf = dir.join("piped.caf");
            ok(&run("-", &caf, &["--format", "caf"]));
            let got = read(&caf);
            assert_eq!(
                (got.channels, got.bits, got.float, got.mask),
                (whole.channels, 32, true, whole.mask),
                "{case}"
            );
            assert!(got.data == whole.data, "{case}: caf from standard input");

            let w64 = dir.join("split.w64");
            let o = run(
                s(input),
                &w64,
                &["--format", "w64", "--sample-format", "s24", "--split-mono"],
            );
            ok(&o);
            let files = split_files(&o).remove(0);
            assert_eq!(files.len(), whole.channels, "{case}");
            for (k, file) in files.iter().enumerate() {
                let mono = read(file);
                assert_eq!((mono.channels, mono.bits, mono.float), (1, 24, false));
                let want: Vec<i64> = floats
                    .iter()
                    .skip(k)
                    .step_by(whole.channels)
                    .map(|&v| to_int(v, 24).0)
                    .collect();
                assert!(mono.ints() == want, "{case}: {}", file.display());
                std::fs::remove_file(file).unwrap();
            }
            assert!(!w64.exists(), "{case}: a split output makes no whole file");

            let pcm = dir.join("piped.pcm");
            ok(&run(
                "-",
                &pcm,
                &["--format", "pcm", "--sample-format", "s32"],
            ));
            let raw = std::fs::read(&pcm).unwrap();
            let got: Vec<i64> = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| i64::from(i32::from_le_bytes(*b)))
                .collect();
            let want: Vec<i64> = floats.iter().map(|&v| to_int(v, 32).0).collect();
            assert!(got == want, "{case}: pcm s32 from standard input");

            for form in [
                &["--format", "caf"][..],
                &["--format", "w64"][..],
                &["--split-mono"][..],
                &["--sample-format", "s24"][..],
            ] {
                let o = oadec(&[&["decode", s(input), "-o", "-"][..], &asked, form].concat());
                refused(&o, "--render writes one file of loudspeaker feeds");
                assert!(o.stdout.is_empty(), "{case} {form:?}");
                let gone = dir.join("gone.caf");
                refused(
                    &run(s(input), &gone, &[form, &["--all-events"][..]].concat()),
                    "--all-events",
                );
                assert!(!gone.exists(), "{case} {form:?}");
            }
            for f in [&reference, &caf, &pcm] {
                std::fs::remove_file(f).unwrap();
            }
        }
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 2, "only the HRIR set is left: {left:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
