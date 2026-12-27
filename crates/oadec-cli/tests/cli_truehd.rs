//! End-to-end checks of the TrueHD delivery paths on the committed fixture
//! (`tests/fixtures/README.md`): the verdict every delivering command
//! reaches, the WAVE header it writes, and what an empty input does.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oadec_truehd::{AccessUnit, Decoder, ExtraKind, Extractor, Repairer, RestartHeader, Unit};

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
    let dir = std::env::temp_dir().join(format!("oadec-cli-thd-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every access unit of a TrueHD file with its parsed framing.
fn units(path: &Path) -> Vec<(Unit, AccessUnit)> {
    let bytes = std::fs::read(path).unwrap();
    let mut extractor = Extractor::new();
    extractor.push(&bytes);
    let mut out = Vec::new();
    let mut config = None;
    let mut take = |unit: Unit, out: &mut Vec<(Unit, AccessUnit)>| {
        let (au, cfg) = AccessUnit::parse(&unit.bytes, config.as_ref()).unwrap();
        config = Some(cfg);
        out.push((unit, au));
    };
    while let Some(unit) = extractor.next_unit().unwrap() {
        take(unit, &mut out);
    }
    let (rest, _) = extractor.finish().unwrap();
    for unit in rest {
        take(unit, &mut out);
    }
    out
}

/// Which byte of an Evolution extra-data block to change.
#[derive(Debug, Clone, Copy)]
enum Site {
    /// The parity byte that closes the block. Nothing but the parity check
    /// can see this one: the frame, and the metadata in it, still parse.
    Parity,
    /// A byte in the middle of the Evolution frame, which breaks the parity
    /// and may break the payload it lands in as well.
    Frame,
}

/// Copies the fixture to `dst` with one byte of the Evolution extra data of a
/// mid-stream access unit changed; returns the unit index and the byte offset.
///
/// The extra-data block is the tail of the access unit: a header word, then
/// (Evolution shape) a frame-length word, the frame, padding and a parity byte
/// over the body. Any change to one byte of the body breaks that parity.
fn corrupt_evolution_extra_data(src: &Path, dst: &Path, site: Site) -> (usize, u64) {
    let all = units(src);
    let (index, offset) = all
        .iter()
        .enumerate()
        .skip(all.len() / 2)
        .find_map(|(i, (unit, au))| {
            let extra = au.extra.as_ref()?;
            let ExtraKind::Evolution { frame, .. } = &extra.kind else {
                return None;
            };
            if frame.len() <= 8 || extra.parity_ok != Some(true) {
                return None;
            }
            let block = unit.offset + au.segments_end() as u64;
            Some((
                i,
                match site {
                    // header word (2), then `length_words` words ending in the parity byte
                    Site::Parity => block + 2 + u64::from(extra.length_words) * 2 - 1,
                    // header word (2) + evo_frame_byte_length word (2), then the frame
                    Site::Frame => block + 4 + (frame.len() / 2) as u64,
                },
            ))
        })
        .expect("a mid-stream access unit with an intact Evolution frame");
    let mut bytes = std::fs::read(src).unwrap();
    bytes[offset as usize] ^= 0x5A;
    std::fs::write(dst, &bytes).unwrap();
    (index, offset)
}

/// The extra-data counters `verify` keeps that fired, from its JSON report:
/// the four checks of the block and the Evolution container parse.
fn extra_counters(report: &serde_json::Value) -> Vec<(&'static str, u64)> {
    [
        "extra_header_parity",
        "extra_truncated",
        "extra_evolution_parity",
        "extra_padding_nonzero",
        "evolution_container_errors",
    ]
    .into_iter()
    .map(|k| (k, report["failures"][k].as_u64().unwrap()))
    .filter(|(_, n)| *n > 0)
    .collect()
}

/// `verify` counts a corrupted Evolution extra-data block; the delivery paths
/// must reach the same verdict on it instead of writing the output and
/// exiting clean, and so must `oamd`, which reports the metadata the block
/// carries.
#[test]
fn a_corrupted_evolution_block_fails_every_delivery_like_verify() {
    for site in [Site::Parity, Site::Frame] {
        let dir = temp(&format!("evo-{site:?}"));
        let clip = dir.join("evo.mlp");
        let (index, offset) =
            corrupt_evolution_extra_data(&fixture("authored-scene.mlp"), &clip, site);
        let clip = clip.to_str().unwrap();

        let verify = oadec(&["verify", "--json", clip]);
        let report: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
        let fired = extra_counters(&report);
        assert!(
            fired.contains(&("extra_evolution_parity", 1)),
            "{site:?}: the byte at {offset} (access unit {index}) did not break the Evolution parity: {fired:?}"
        );
        if let Site::Parity = site {
            assert_eq!(
                fired,
                [("extra_evolution_parity", 1)],
                "the parity byte is seen by the parity check alone"
            );
        }
        assert_eq!(verify.status.code(), Some(7), "verify: {fired:?}");

        let oamd = oadec(&["oamd", "--json", clip]);
        let summary: serde_json::Value = serde_json::from_slice(&oamd.stdout).unwrap();
        assert_eq!(
            oamd.status.code(),
            Some(7),
            "{site:?}: oamd on a stream verify rejects for {fired:?}: {summary}"
        );
        assert_eq!(summary["clean"], false, "{site:?}: {summary}");
        assert!(
            summary["extra_data_faults"].as_u64().unwrap() >= 1,
            "{site:?}: {summary}"
        );

        let base = dir.join("d");
        let damf = oadec(&[
            "decode",
            clip,
            "--format",
            "damf",
            "-o",
            base.to_str().unwrap(),
        ]);
        let err = stderr(&damf);
        assert_eq!(
            damf.status.code(),
            Some(7),
            "{site:?}: decode --format damf on a stream verify rejects for {fired:?}: {err}"
        );
        assert!(
            err.contains("Evolution parity failures"),
            "{site:?}: the damf run names the fault: {err}"
        );

        let wav = dir.join("w.wav");
        let wav_run = oadec(&[
            "decode",
            clip,
            "-p",
            "3",
            "--format",
            "wav",
            "-o",
            wav.to_str().unwrap(),
        ]);
        let err = stderr(&wav_run);
        assert_eq!(
            wav_run.status.code(),
            Some(7),
            "{site:?}: decode --format wav on a stream verify rejects for {fired:?}: {err}"
        );
        assert!(
            err.contains("Evolution parity failures"),
            "{site:?}: the wav run names the fault: {err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// The channel count and `dwChannelMask` of a WAVE file's `fmt ` chunk.
fn wave_format(path: &Path) -> (u16, u32) {
    let b = std::fs::read(path).unwrap();
    assert!(matches!(&b[..4], b"RIFF" | b"RF64"), "{}", path.display());
    assert_eq!(&b[8..12], b"WAVE");
    let mut at = 12;
    while at + 8 <= b.len() {
        let size = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        if &b[at..at + 4] == b"fmt " {
            let body = &b[at + 8..at + 8 + size];
            return (
                u16::from_le_bytes(body[2..4].try_into().unwrap()),
                u32::from_le_bytes(body[20..24].try_into().unwrap()),
            );
        }
        at += 8 + size + (size & 1);
    }
    panic!("no fmt chunk in {}", path.display());
}

/// The channel mask says which speaker each channel is for, so it is written
/// only when it can say that of every channel, in the order they are written.
/// The objects of presentation 3 have no speaker, and `--order stream` puts
/// the side pair of 7.1 where the mask says the back pair is.
#[test]
fn the_wave_mask_is_written_only_when_it_is_true() {
    let dir = temp("mask");
    let clip = fixture("authored-scene.mlp");
    let out = dir.join("m.wav");
    for (extra, channels, mask, warned) in [
        (&["-p", "2"][..], 8, 0x63F, false),
        (&["-p", "2", "--order", "stream"][..], 8, 0, true),
        (&["-p", "3"][..], 12, 0, true),
    ] {
        let mut args = vec![
            "decode",
            clip.to_str().unwrap(),
            "--format",
            "wav",
            "-o",
            out.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let run = oadec(&args);
        let err = stderr(&run);
        assert_eq!(run.status.code(), Some(0), "{extra:?}: {err}");
        assert_eq!(wave_format(&out), (channels, mask), "{extra:?}: {err}");
        assert_eq!(
            err.contains("writing an unassigned mask"),
            warned,
            "{extra:?}: {err}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `verify --decode` decodes every presentation the stream carries and reports
/// the lossless check words the decoder evaluated, which the scan alone
/// cannot: it parses the segments but makes no samples to check them against.
#[test]
fn verify_decode_reports_the_lossless_checks_of_every_presentation() {
    let clip = fixture("authored-scene.mlp");
    let clip = clip.to_str().unwrap();
    let run = oadec(&["verify", "--decode", "--json", clip]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    let checks = &report["lossless_checks"];
    let evaluated = checks["evaluated"].as_u64().unwrap();
    assert!(evaluated > 0, "{checks}");
    assert_eq!(checks["failed"].as_u64(), Some(0), "{checks}");
    let per = checks["per_presentation"].as_array().unwrap();
    let presentations: Vec<u64> = per
        .iter()
        .map(|p| p["presentation"].as_u64().unwrap())
        .collect();
    assert_eq!(presentations, [0, 1, 2, 3], "the fixture carries four");
    assert_eq!(
        per.iter()
            .map(|p| p["evaluated"].as_u64().unwrap())
            .sum::<u64>(),
        evaluated
    );
    assert!(per.iter().all(|p| p["error"].is_null()), "{checks}");
    assert_eq!(report["clean"], serde_json::Value::Bool(true));

    let text = oadec(&["verify", "--decode", clip]);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains(&format!(
            "Lossless checks:   {evaluated} evaluated, 0 failed"
        )),
        "{stdout}"
    );

    // without the flag there is no statistic, rather than a zero one
    let plain = oadec(&["verify", "--json", clip]);
    let report: serde_json::Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert!(
        report["lossless_checks"].is_null(),
        "{}",
        report["lossless_checks"]
    );
}

/// `max_bits` is held to what it states, the sign counted: a copy that states
/// as many bits as its samples need is clean, one that states a bit less or
/// none at all is not, by `verify --decode` and by a decode alike.
#[test]
fn r19_p11_a_stream_over_its_max_bits_by_one_bit_is_a_finding() {
    let units = units(&fixture("truehd-20-44k.thd"));
    let sync = units[0].1.major_sync.as_ref().unwrap();
    let mut decoder = Decoder::new(sync, 0).unwrap();
    let mut needs = 0;
    for (unit, _) in &units {
        let decoded = decoder.decode(&unit.bytes).unwrap();
        for &v in decoded.pcm.iter().flat_map(|row| &row[..decoded.channels]) {
            needs = needs.max(33 - (v ^ (v >> 31)).leading_zeros() as u8);
        }
    }
    let dir = temp("max-bits");
    let path = dir.join("stated.thd");
    let out = dir.join("out.wav");
    let (path_s, out_s) = (path.to_str().unwrap(), out.to_str().unwrap());
    for (stated, exit) in [(needs, 0), (needs - 1, 7), (0, 7)] {
        let mut repairer = Repairer::new();
        let mut config = None;
        let mut stream = Vec::new();
        for (unit, au) in &units {
            let mut bytes = unit.bytes.clone();
            let (_, now) = AccessUnit::parse(&bytes, config.as_ref()).unwrap();
            for i in 0..au.directory.len() {
                let range = au.segment_range(i);
                if RestartHeader::peek(&bytes[range.clone()], &now, i).is_some() {
                    // `max_bits` and its repeat, 80 bits into the segment
                    let word = &mut bytes[range.start + 10..][..2];
                    let bits = u16::from(stated) << 11 | u16::from(stated) << 6;
                    let kept = u16::from(word[1] & 0x3F);
                    word.copy_from_slice(&(bits | kept).to_be_bytes());
                }
            }
            repairer.repair(&mut bytes);
            stream.extend_from_slice(&bytes);
            config = Some(now);
        }
        std::fs::write(&path, stream).unwrap();
        let run = oadec(&["verify", "--decode", "--json", path_s]);
        assert_eq!(run.status.code(), Some(exit), "{stated}: {}", stderr(&run));
        let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
        assert_eq!(report["clean"], exit == 0, "{stated}");
        let said = String::from_utf8_lossy(&run.stdout).contains("decode.max_bits");
        assert_eq!(said, exit != 0, "{stated}");
        let run = oadec(&["decode", path_s, "-o", out_s]);
        assert_eq!(run.status.code(), Some(exit), "{stated}: {}", stderr(&run));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A decode of a file that holds no TrueHD stream has nothing to deliver and
/// says so with exit 2, whatever the format. The WAVE and PCM outputs used to
/// print "nothing decoded" and exit as if the run had been judged.
#[test]
fn a_file_without_a_stream_is_refused_by_every_decode_format() {
    let dir = temp("no-stream");
    let empty = dir.join("empty.thd");
    std::fs::write(&empty, b"").unwrap();
    // a seeded xorshift: the same megabyte on every run
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let noise_bytes: Vec<u8> = (0..1 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    let noise = dir.join("noise.thd");
    std::fs::write(&noise, &noise_bytes).unwrap();
    for input in [&empty, &noise] {
        for format in ["wav", "pcm", "damf", "adm"] {
            let out = dir.join(format!("out-{format}"));
            let run = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "-o",
                out.to_str().unwrap(),
            ]);
            assert_eq!(
                run.status.code(),
                Some(2),
                "{} --format {format}: {}",
                input.display(),
                stderr(&run)
            );
            assert!(
                !stderr(&run).trim().is_empty(),
                "{} --format {format} exited 2 without a word",
                input.display()
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A fault in what a decode does not read is still a fault of the stream.
/// Presentation 0 decodes substream 0 alone, so one bit changed in substream 1
/// left every TrueHD delivery of it clean: the PCM and WAVE decodes exited 0,
/// and `compare` called the copy bit-exact and clean against the decode of the
/// intact fixture, while `verify` exited 7. The review loop found the same on a
/// stream whose object metadata will not parse. Every TrueHD delivery takes the
/// verdict of `verify` now, and the intact fixture still compares clean.
#[test]
fn a_fault_only_verify_reads_fails_every_truehd_delivery() {
    let dir = temp("unread");
    let fixture_path = fixture("authored-scene.mlp");
    let mut bytes = std::fs::read(&fixture_path).unwrap();
    // access unit 101 carries no major sync; the middle of it is substream 1
    let mut at = 0;
    for _ in 0..101 {
        at += usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]) & 0x0FFF) * 2;
    }
    let length = usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]) & 0x0FFF) * 2;
    bytes[at + length / 2] ^= 0x10;
    let copy = dir.join("substream-1.mlp");
    std::fs::write(&copy, &bytes).unwrap();
    let copy = copy.to_str().unwrap();
    let intact = fixture_path.to_str().unwrap();

    let verify = oadec(&["verify", "--json", copy]);
    let report: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(verify.status.code(), Some(7), "{report}");
    assert!(
        report["failures"]["segment_parity"].as_u64().unwrap_or(0) > 0,
        "{report}"
    );

    let reference = dir.join("p0.pcm");
    let reference = reference.to_str().unwrap();
    let out = oadec(&[
        "decode", intact, "-p", "0", "--format", "pcm", "-o", reference,
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    for format in ["pcm", "wav"] {
        let target = dir.join(format!("copy.{format}"));
        let out = oadec(&[
            "decode",
            copy,
            "-p",
            "0",
            "--format",
            format,
            "-o",
            target.to_str().unwrap(),
        ]);
        assert_eq!(
            out.status.code(),
            Some(7),
            "decode -p 0 --format {format}: {}",
            stderr(&out)
        );
    }

    let compare = |file: &str| {
        oadec(&[
            "compare",
            file,
            "-p",
            "0",
            "--reference",
            reference,
            "--reference-format",
            "s24le",
        ])
    };
    let out = compare(intact);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let out = compare(copy);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("result: BIT-EXACT"), "{text}");
    assert_eq!(out.status.code(), Some(7), "{text}{}", stderr(&out));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `decode --start` begins at the first major sync at or after the requested
/// time. Applying a restart header clears the filter history of every substream,
/// so that access unit is a clean entry point and what the run writes is the
/// tail of a full decode, byte for byte. The run says where it landed, because
/// the snap forward can be as long as a major sync interval.
#[test]
fn a_decode_that_starts_inside_the_stream_is_the_tail_of_a_full_one() {
    let dir = temp("seek");
    let stream = fixture("authored-scene.mlp");
    let stream = stream.to_str().unwrap();
    let whole = dir.join("whole.pcm");
    let part = dir.join("part.pcm");

    let full = oadec(&[
        "decode",
        stream,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        whole.to_str().unwrap(),
    ]);
    assert_eq!(full.status.code(), Some(0), "{}", stderr(&full));

    let cut = oadec(&[
        "decode",
        stream,
        "-p",
        "2",
        "--format",
        "pcm",
        "--start",
        "0.5",
        "-o",
        part.to_str().unwrap(),
    ]);
    assert_eq!(cut.status.code(), Some(0), "{}", stderr(&cut));
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&cut.stdout),
        String::from_utf8_lossy(&cut.stderr)
    );
    assert!(
        said.contains("starting at"),
        "the run must say where it started: {said}"
    );

    let whole_bytes = std::fs::read(&whole).unwrap();
    let part_bytes = std::fs::read(&part).unwrap();
    assert!(
        !part_bytes.is_empty() && part_bytes.len() < whole_bytes.len(),
        "a start inside the stream writes less: {} of {}",
        part_bytes.len(),
        whole_bytes.len()
    );
    let tail = &whole_bytes[whole_bytes.len() - part_bytes.len()..];
    assert_eq!(
        tail,
        &part_bytes[..],
        "the samples a started decode writes are not the tail of a full one"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--start` is exact only where a restart header re-initialises the decoder,
/// which is the TrueHD sample output. On an E-AC-3 stream, whose decoder carries
/// enhanced coupling, a held frame and a pre-noise queue across frames, and on
/// the object outputs, whose writers walk the whole programme for one metadata
/// timeline, it cannot be honoured -- so it is refused with the reason rather
/// than swallowed, which is what this round fixed for the measurement overrides.
#[test]
fn a_start_is_refused_where_it_cannot_be_honoured() {
    let dir = temp("seek-guard");
    let thd = fixture("authored-scene.mlp");
    let thd = thd.to_str().unwrap();
    let ec3 = fixture("authored-scene.ec3");
    let ec3 = ec3.to_str().unwrap();

    for (stream, format) in [(ec3, "pcm"), (ec3, "damf"), (thd, "damf")] {
        let out = oadec(&[
            "decode",
            stream,
            "-p",
            if format == "damf" { "3" } else { "2" },
            "--format",
            format,
            "--start",
            "0.5",
            "-o",
            dir.join("refused").to_str().unwrap(),
        ]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{stream} --format {format} took --start: {}",
            stderr(&out)
        );
        let said = stderr(&out);
        assert!(
            said.contains("--start begins a TrueHD decode"),
            "the refusal must say what --start applies to: {said}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A start the stream never reaches says so, and says how long the stream is.
///
/// Every access unit is swallowed and nothing is decoded, which reaches the same
/// place as a file that carried no stream at all -- but the cause is not the
/// same, and the complaint for an empty file ("no TrueHD access unit ... found")
/// is false here: the file is full of them. Naming the wrong cause is the defect
/// this round fixed once already, where Dolby's own decoder reported an Evolution
/// validity failure as "presentation is not available".
#[test]
fn a_start_past_the_end_of_the_stream_names_its_own_cause() {
    let dir = temp("seek-past-end");
    let stream = fixture("authored-scene.mlp");
    let stream = stream.to_str().unwrap();
    let out_path = dir.join("nothing.pcm");

    let out = oadec(&[
        "decode",
        stream,
        "-p",
        "2",
        "--format",
        "pcm",
        "--start",
        "9999",
        "-o",
        out_path.to_str().unwrap(),
    ]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(2), "a start past the end: {said}");
    assert!(
        said.contains("past the end of the stream"),
        "the refusal must name its own cause: {said}"
    );
    assert!(
        said.contains("2.000 s"),
        "and the length the stream actually has, so a reachable time can be chosen: {said}"
    );
    assert!(
        !said.contains("no TrueHD access unit"),
        "the file is full of access units; that complaint belongs to an empty one: {said}"
    );
    assert!(
        !out_path.exists(),
        "a refused start must not leave an empty output behind"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A unit that ends exactly at the requested time is before the start.
///
/// The rule swallows an access unit while it ends at or before the target, so
/// the boundary is the one place where `<=` and `<` differ, and a start that
/// falls anywhere else cannot tell them apart -- which is why the mutation round
/// found this rule held by nothing. Major syncs of the fixture are at units 0,
/// 125 and 250; unit 125 covers samples 5000 to 5039, so a target of exactly
/// 5040 is its end and it must be skipped, landing at unit 250. One sample
/// earlier and unit 125 is where the decode begins.
#[test]
fn a_start_lands_on_the_unit_whose_end_passes_the_requested_time() {
    let dir = temp("seek-boundary");
    let stream = fixture("authored-scene.mlp");
    let stream = stream.to_str().unwrap();

    // 0.1049 s is 5035 samples: inside unit 125, which therefore begins the decode
    // 0.105  s is 5040 samples: exactly the end of unit 125, which is thus before the start
    for (start, expected) in [("0.1049", 5000u64), ("0.105", 10000)] {
        let out = oadec(&[
            "decode",
            stream,
            "-p",
            "2",
            "--format",
            "pcm",
            "--start",
            start,
            "-o",
            dir.join(format!("b{start}.pcm")).to_str().unwrap(),
        ]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let said = stderr(&out);
        let sample = said
            .split("starting at sample ")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("the run must say where it started: {said}"));
        assert_eq!(
            sample, expected,
            "--start {start} began at sample {sample}, not {expected}: a unit that ends at \
             or before the requested time is before the start"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The announced sample is where the decode actually began.
///
/// A correct tail does not prove this: the bytes written are the same whatever
/// number the run prints, so an announcement that lies is invisible to every
/// other check here. The arithmetic that catches it is the one the corpus
/// measurement used -- what the full decode wrote, minus what the started decode
/// wrote, must be exactly the announced sample count times the bytes of a frame.
/// Presentation 2 of the fixture is 8 channels of 24-bit, so a frame is 24 bytes.
#[test]
fn the_announced_sample_is_where_the_output_actually_begins() {
    let dir = temp("seek-announce");
    let stream = fixture("authored-scene.mlp");
    let stream = stream.to_str().unwrap();
    let whole = dir.join("whole.pcm");
    let part = dir.join("part.pcm");

    let full = oadec(&[
        "decode",
        stream,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        whole.to_str().unwrap(),
    ]);
    assert_eq!(full.status.code(), Some(0), "{}", stderr(&full));

    let cut = oadec(&[
        "decode",
        stream,
        "-p",
        "2",
        "--format",
        "pcm",
        "--start",
        "0.5",
        "-o",
        part.to_str().unwrap(),
    ]);
    assert_eq!(cut.status.code(), Some(0), "{}", stderr(&cut));

    let said = stderr(&cut);
    let announced = said
        .split("starting at sample ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the run must say where it started: {said}"));
    assert!(
        announced > 0,
        "a start of 0.5 s cannot begin at sample 0: {said}"
    );

    const BYTES_PER_FRAME: u64 = 8 * 3; // presentation 2, 24-bit
    let whole_len = std::fs::metadata(&whole).unwrap().len();
    let part_len = std::fs::metadata(&part).unwrap().len();
    assert_eq!(
        whole_len - part_len,
        announced * BYTES_PER_FRAME,
        "the run announced sample {announced}, but the output is short by {} bytes, which is \
         {} frames: the announcement does not say where the output begins",
        whole_len - part_len,
        (whole_len - part_len) / BYTES_PER_FRAME
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Progress is for a person watching, and for nobody else.
///
/// Four tools parse oadec's stderr, a media test reads it as text, and most of
/// the assertions in this file match on it. A progress indicator that wrote
/// unconditionally would break them all, and worse, would corrupt the logs the
/// measurement scripts keep. It is rendered only when stderr is a terminal; a
/// piped run -- which is what a test, a tool and a shell pipeline all are --
/// must carry no trace of it.
#[test]
fn a_piped_run_carries_no_progress() {
    let dir = temp("progress-piped");
    let stream = fixture("authored-scene.mlp");
    let out = oadec(&[
        "decode",
        stream.to_str().unwrap(),
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        dir.join("out.pcm").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let said = stderr(&out);
    assert!(
        !said.contains('\r'),
        "a piped run must not redraw a line: {said:?}"
    );
    assert!(
        !said.contains('%'),
        "a piped run must not print a percentage: {said:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A run that finishes cleanly says so.
///
/// The summary ends with the speed, which reads like a measurement rather than
/// an answer to "did it work". One word on the last line says it did.
#[test]
fn a_clean_decode_says_it_is_done() {
    let dir = temp("progress-done");
    let stream = fixture("authored-scene.mlp");
    let out = oadec(&[
        "decode",
        stream.to_str().unwrap(),
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        dir.join("out.pcm").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let said = stderr(&out);
    assert!(
        said.lines().last().is_some_and(|l| l.trim() == "done"),
        "a clean decode must end by saying so: {said:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A decode that wrote its objects cleanly says so, on every object path.
///
/// `done` was added to the PCM and WAVE path only, and the test for it used
/// `--format pcm`; the DAMF and ADM writers go through their own code and never
/// said it -- and that is the path the owner actually runs, a whole film to DAMF
/// for the Dolby encoder. It is said once now, where every decode path's verdict
/// becomes an exit code, and only when that verdict is clean.
#[test]
fn a_clean_object_decode_says_it_is_done() {
    let dir = temp("done-objects");
    let stream = fixture("authored-scene.mlp");
    for format in ["damf", "adm"] {
        let base = dir.join(format);
        let out = oadec(&[
            "decode",
            stream.to_str().unwrap(),
            "--format",
            format,
            "-o",
            base.to_str().unwrap(),
        ]);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(0), "{format}: {said}");
        assert!(
            said.lines().last().is_some_and(|l| l.trim() == "done"),
            "a clean {format} decode must end by saying so: {said:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A decode that fails a check must not end on a word that reads as success.
///
/// The PCM path printed `done` straight after its summary, before the checks of
/// `verify` were joined and reported -- so a decode that wrote its samples and
/// then found the stream faulty said `done` and, a line later, that the output
/// was not trustworthy. `done` belongs to a clean verdict and to nothing else.
#[test]
fn a_decode_that_fails_a_check_does_not_say_done() {
    let dir = temp("done-faulty");
    let clip = dir.join("faulty.mlp");
    corrupt_evolution_extra_data(&fixture("authored-scene.mlp"), &clip, Site::Parity);
    let clip = clip.to_str().unwrap();
    for format in ["pcm", "damf"] {
        let target = dir.join(format!("out-{format}"));
        let target = target.to_str().unwrap();
        let out = oadec(&["decode", clip, "--format", format, "-o", target]);
        let said = stderr(&out);
        assert_eq!(
            out.status.code(),
            Some(7),
            "{format} on a faulty stream: {said}"
        );
        assert!(
            !said.lines().any(|l| l.trim() == "done"),
            "a {format} decode that failed a check said done: {said:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The DVD-Audio sync pattern inside a damaged TrueHD unit is damage, not the
/// end of the run.
///
/// The extractor and the framing took either sync pattern for a major sync and
/// refused the DVD-Audio one outright, so four bytes landing in the wrong place
/// of a damaged unit ended every command with exit 2 and no report -- for a
/// fault that a resync recovers from like any other. Once a stream is locked
/// only its own pattern opens a major sync: the unit fails its parity, the
/// stream resyncs at the next major sync, and each command reaches the verdict
/// it reaches for any damage.
#[test]
fn a_dvd_audio_pattern_in_a_damaged_unit_is_damage_not_the_end_of_the_run() {
    let src = fixture("authored-scene.mlp");
    let all = units(&src);
    let (unit, _) = all
        .iter()
        .skip(all.len() / 2)
        .find(|(u, _)| !u.has_major_sync)
        .expect("a mid-stream minor-sync unit");
    let mut bytes = std::fs::read(&src).unwrap();
    let at = unit.offset as usize + 4;
    bytes[at..at + 4].copy_from_slice(&[0xF8, 0x72, 0x6F, 0xBB]);
    let dir = temp("foreign-sync");
    let clip = dir.join("foreign.mlp");
    std::fs::write(&clip, &bytes).unwrap();
    let clip = clip.to_str().unwrap();

    let verify = oadec(&["verify", "--json", clip]);
    assert_eq!(verify.status.code(), Some(7), "verify: {}", stderr(&verify));
    let report: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert!(report["foreign_syncs"].as_u64().unwrap() >= 1, "{report}");
    assert!(
        report["failures"]["resyncs"].as_u64().unwrap() >= 1,
        "{report}"
    );

    let target = dir.join("out.pcm");
    let decode = oadec(&[
        "decode",
        clip,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        target.to_str().unwrap(),
    ]);
    assert_eq!(decode.status.code(), Some(7), "decode: {}", stderr(&decode));
    std::fs::remove_dir_all(&dir).ok();
}

/// `info --json` keeps the per-substream statistics of the pass.
///
/// The declared substream count is written under `substreams`, the key the
/// pass uses for its statistics, so they were dropped from every `info --json`
/// report; they are kept under `substream_stats`.
#[test]
fn info_json_keeps_the_per_substream_statistics() {
    let out = oadec(&[
        "info",
        "--json",
        fixture("authored-scene.mlp").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let count = report["substreams"].as_u64().unwrap();
    let stats = report["substream_stats"].as_array().unwrap();
    assert_eq!(stats.len(), 4);
    for (i, st) in stats.iter().enumerate().take(count as usize) {
        assert!(st["segments"].as_u64().unwrap() > 0, "substream {i}: {st}");
    }
}

/// One bit in the four bytes in front of a major sync is one loss of sync:
/// the units up to the next major sync are passed over, and every unit from
/// there on is delivered.
///
/// The extractor used to find the unit it had refused again, by that unit's
/// own major sync and a byte late. `verify` then said five losses of sync
/// for one, and a header read from the wrong place took whatever length its
/// bytes claimed: on this stream, for some of these bits, more than the
/// stream had left, so that the 78 good units behind the damage were
/// reported as trailing bytes.
#[test]
fn one_bit_in_front_of_a_major_sync_is_one_loss_of_sync() {
    let dir = temp("front");
    let source = fixture("truehd-20-44k.thd");
    let clean = std::fs::read(&source).unwrap();
    let all = units(&source);
    let with_sync: Vec<usize> = (0..all.len())
        .filter(|&i| all[i].0.has_major_sync)
        .collect();
    // the second unit with a major sync, and the one sync is found again at
    let (damaged, next) = (with_sync[1], with_sync[2]);
    let at = all[damaged].0.offset as usize;
    let lost = all[next].0.offset - all[damaged].0.offset;
    let path = dir.join("front.thd");
    for bit in 0..32 {
        let mut copy = clean.clone();
        copy[at + bit / 8] ^= 0x80 >> (bit % 8);
        std::fs::write(&path, &copy).unwrap();
        let out = oadec(&["verify", "--json", path.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(7), "bit {bit}: {}", stderr(&out));
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let failures = &report["failures"];
        assert_eq!(failures["resyncs"], 1, "bit {bit}: {failures}");
        assert_eq!(failures["skipped_bytes"], lost, "bit {bit}: {failures}");
        assert_eq!(failures["trailing_bytes"], 0, "bit {bit}: {failures}");
        assert_eq!(failures["framing_errors"], 0, "bit {bit}: {failures}");
        assert_eq!(
            report["units"],
            all.len() - (next - damaged),
            "bit {bit}: {report}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A major sync whose CRC fails is one failure in the report. It used to be
/// two: counted where its unit was refused, and again by the search for sync
/// that met the same major sync three bytes on.
#[test]
fn a_major_sync_whose_crc_fails_is_reported_once() {
    let dir = temp("crc");
    let source = fixture("truehd-20-44k.thd");
    let mut copy = std::fs::read(&source).unwrap();
    let all = units(&source);
    let second = all.iter().filter(|(unit, _)| unit.has_major_sync).nth(1);
    let at = second.unwrap().0.offset as usize;
    // ten bytes into the major sync, under its CRC
    copy[at + 4 + 10] ^= 0x04;
    let path = dir.join("crc.thd");
    std::fs::write(&path, &copy).unwrap();
    let out = oadec(&["verify", "--json", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(7), "{}", stderr(&out));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failures"]["major_sync_crc"], 1, "{report}");
    assert_eq!(report["failures"]["resyncs"], 1, "{report}");
    let finding = report["diagnostics"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["rule"] == "sync.crc")
        .expect("the failed CRC is a finding");
    assert_eq!(finding["magnitude"], 1, "{finding}");
    std::fs::remove_dir_all(&dir).ok();
}

/// An option that is about the other family of streams is refused on a TrueHD
/// stream, whatever is to be written from it: the four of the AC-3 decoder,
/// which has a core, a dither, a pre-noise correction and a coupling to
/// decode, and the four readings of the JOC matrices. Each was taken and
/// changed nothing, so that a measurement made with it was the measurement
/// without it under another name.
#[test]
fn an_option_of_the_ac3_family_is_refused_on_truehd() {
    let dir = temp("other-family");
    let thd = fixture("authored-scene.mlp");
    let thd = thd.to_str().unwrap();
    let target = dir.join("refused");
    for (options, says) in [
        (
            ["--core-only", "--no-dither", "--no-tpnp", "--ecpl-spec"],
            "are about the decode of an AC-3 or E-AC-3 stream; they do not apply to a TrueHD stream",
        ),
        (
            [
                "--no-clip-gain",
                "--flat-quadrature",
                "--sparse-as-printed",
                "--steep-as-printed",
            ],
            "are about the JOC object decode: they apply to an E-AC-3 stream with --format damf or adm",
        ),
    ] {
        for option in options {
            for format in ["pcm", "wav", "damf", "adm"] {
                let objects = matches!(format, "damf" | "adm");
                let out = oadec(&[
                    "decode",
                    thd,
                    "-p",
                    if objects { "3" } else { "2" },
                    "--format",
                    format,
                    option,
                    "-o",
                    target.to_str().unwrap(),
                ]);
                let said = stderr(&out);
                assert_eq!(
                    out.status.code(),
                    Some(2),
                    "{option} --format {format}: {said}"
                );
                assert!(said.contains(says), "{option} --format {format}: {said}");
            }
        }
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "a refusal wrote {left:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// `compare` on a TrueHD stream refuses what is about an AC-3 family
/// comparison, and keeps the presentation and the reference format it has
/// when it is given neither: 2, and 32-bit integers.
#[test]
fn compare_refuses_an_option_of_the_ac3_family_on_truehd() {
    let dir = temp("compare-other-family");
    let thd = fixture("authored-scene.mlp");
    let thd = thd.to_str().unwrap();
    let reference = dir.join("p2.pcm");
    let decoded = oadec(&[
        "decode",
        thd,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        reference.to_str().unwrap(),
    ]);
    assert_eq!(decoded.status.code(), Some(0), "{}", stderr(&decoded));
    // 24-bit samples as the decode writes them; the comparison is told so,
    // and the presentation it is not told is the one that was decoded
    let same = oadec(&[
        "compare",
        thd,
        "-r",
        reference.to_str().unwrap(),
        "--reference-format",
        "s24le",
    ]);
    assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
    // The format it is not told is 32-bit: the same samples with a low byte
    // under each compare equal with neither option given.
    let wide = dir.join("p2.s32");
    let narrow = std::fs::read(&reference).unwrap();
    let mut samples = Vec::with_capacity(narrow.len() / 3 * 4);
    for sample in narrow.as_chunks::<3>().0 {
        samples.push(0);
        samples.extend_from_slice(sample);
    }
    std::fs::write(&wide, samples).unwrap();
    let same = oadec(&["compare", thd, "-r", wide.to_str().unwrap()]);
    assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
    for (option, says) in [
        (&["--core-only"][..], "they do not apply to a TrueHD stream"),
        (&["--no-dither"], "they do not apply to a TrueHD stream"),
        (&["--no-tpnp"], "they do not apply to a TrueHD stream"),
        (&["--ecpl-spec"], "they do not apply to a TrueHD stream"),
        (&["--worst", "3"], "a TrueHD comparison is exact"),
    ] {
        let mut args = vec![
            "compare",
            thd,
            "-r",
            reference.to_str().unwrap(),
            "--reference-format",
            "s24le",
        ];
        args.extend(option);
        let out = oadec(&args);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(2), "{option:?}: {said}");
        assert!(said.contains(says), "{option:?}: {said}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The options of an object output have nowhere to go in samples, and those
/// of one object format have nowhere to go in the other: a frame rate is in
/// the header of a DAMF set and in no ADM file, and the origin tag, the
/// profile rate and the interpolation are in an ADM file and in no DAMF
/// set. Each is refused there, given at its default as much as away from
/// it, for a stream of either family, and nothing is written. Where they
/// apply they are taken together.
#[test]
fn an_option_of_an_object_output_is_refused_where_it_has_nowhere_to_go() {
    let dir = temp("nowhere-to-go");
    let ledger = dir.join("loss.json");
    let ledger = ledger.to_str().unwrap();
    let target = dir.join("out");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let stream = fixture(name);
        let stream = stream.to_str().unwrap();
        let run = |format: &str, options: &[&str]| {
            let mut args = vec!["decode", stream, "--format", format];
            args.extend(options);
            args.extend(["-o", target.to_str().unwrap()]);
            oadec(&args)
        };
        let refused = |format: &str, options: &[&str], says: &str| {
            let out = run(format, options);
            let said = stderr(&out);
            assert_eq!(
                out.status.code(),
                Some(2),
                "{name} {options:?} --format {format}: {said}"
            );
            assert!(
                said.contains(says),
                "{name} {options:?} --format {format}: {said}"
            );
        };
        for format in ["pcm", "wav"] {
            for options in [
                &["--no-bed-conform"][..],
                &["--all-events"],
                &["--loss-report", ledger],
                &["--isf", "drop"],
                &["--isf", "error"],
                &["--fps", "24"],
                &["--fps", "25"],
                &["--dolby-origin-tag"],
                &["--adm-allow-non-profile-rate"],
                &["--adm-interpolation", "profile"],
            ] {
                refused(format, options, "are about an object output");
            }
        }
        for options in [
            &["--dolby-origin-tag"][..],
            &["--adm-allow-non-profile-rate"],
            &["--adm-interpolation", "profile"],
            &["--adm-interpolation", "real"],
        ] {
            refused("damf", options, "are about an ADM BWF file");
        }
        for rate in ["24", "25"] {
            refused(
                "adm",
                &["--fps", rate],
                "--fps is the frame rate in the header of a DAMF set",
            );
        }
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{name}: a refusal wrote {left:?}");

        let together = run(
            "damf",
            &[
                "--fps",
                "25",
                "--no-bed-conform",
                "--all-events",
                "--isf",
                "drop",
                "--loss-report",
                ledger,
            ],
        );
        assert_eq!(
            together.status.code(),
            Some(0),
            "{name}: {}",
            stderr(&together)
        );
        let together = run(
            "adm",
            &[
                "--dolby-origin-tag",
                "--adm-interpolation",
                "profile",
                "--adm-allow-non-profile-rate",
                "--no-bed-conform",
            ],
        );
        assert_eq!(
            together.status.code(),
            Some(0),
            "{name}: {}",
            stderr(&together)
        );
        for entry in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The channel order is an option of a sample output: an object output has
/// its beds and its objects in the order its format gives them, whatever is
/// asked. Asked of one it is refused, at its default as much as away from
/// it, for a stream of either family, and nothing is written; a sample
/// output takes it.
#[test]
fn a_channel_order_is_refused_with_an_object_output() {
    let dir = temp("order-of-objects");
    let target = dir.join("out");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let stream = fixture(name);
        let stream = stream.to_str().unwrap();
        let run = |format: &str, order: &str| {
            oadec(&[
                "decode",
                stream,
                "--format",
                format,
                "--order",
                order,
                "-o",
                target.to_str().unwrap(),
            ])
        };
        for format in ["damf", "adm"] {
            for order in ["interchange", "stream"] {
                let out = run(format, order);
                let said = stderr(&out);
                assert_eq!(
                    out.status.code(),
                    Some(2),
                    "{name} --order {order} --format {format}: {said}"
                );
                assert!(
                    said.contains("--order names the channel order of a sample output"),
                    "{name} --order {order} --format {format}: {said}"
                );
            }
        }
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{name}: a refusal wrote {left:?}");
        for format in ["pcm", "wav"] {
            for order in ["interchange", "stream"] {
                let out = run(format, order);
                assert_eq!(
                    out.status.code(),
                    Some(0),
                    "{name} --order {order} --format {format}: {}",
                    stderr(&out)
                );
            }
        }
        std::fs::remove_file(&target).unwrap();
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// What an Evolution frame declares of itself is counted, and what stands
/// out is filed at its access unit: a syntax version other than 0, the
/// reserved code for the length of its primary word, and a key identifier
/// or a length of a word that the frame before did not declare. The first
/// and the last are information and fail nothing; the reserved code is a
/// warning, as it was. The frames are those of the fixture, with the bits
/// that say these things changed and the parity of the extra data put
/// right. The protection words are left as they were: nothing reads them.
#[test]
fn what_an_evolution_frame_declares_of_itself_is_filed_at_its_unit() {
    let dir = temp("evo-declared");
    let source = fixture("authored-scene.mlp");
    let sound = std::fs::read(&source).unwrap();
    // the access units that carry a frame, and where each frame begins: behind
    // the header word of the extra data and the length word of the frame
    let frames: Vec<(usize, usize, Vec<u8>)> = units(&source)
        .iter()
        .enumerate()
        .filter_map(|(i, (unit, au))| {
            let frame = au.extra.as_ref()?.evolution_frame()?;
            Some((
                i,
                unit.offset as usize + au.segments_end() + 4,
                frame.to_vec(),
            ))
        })
        .collect();
    let count = frames.len() as u64;
    assert!(count >= 3, "{count} frames");
    let middle = frames.len() / 2;
    let (unit, at, frame) = frames[middle].clone();
    let next_unit = frames[middle + 1].0;
    assert_eq!(&sound[at..at + frame.len()], frame.as_slice());
    let declared = oadec_emdf::container::parse_evolution(&frame).unwrap();
    assert_eq!((declared.version, declared.key_id), (0, 0));
    assert_eq!(
        (
            declared.protection.primary_code,
            declared.protection.secondary_code
        ),
        (1, 0),
        "a primary word of eight bits and no secondary one"
    );

    let verify = |name: &str, edit: &dyn Fn(&mut [u8])| {
        let mut bytes = sound.clone();
        edit(&mut bytes[at..at + frame.len()]);
        let (repaired, _) = oadec_truehd::repair_stream(&mut bytes);
        assert!(repaired.any(), "{name}: the parity of the extra data");
        let file = dir.join(name);
        std::fs::write(&file, &bytes).unwrap();
        let out = oadec(&["verify", "--json", file.to_str().unwrap()]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{name}: {e}: {}", stderr(&out)));
        (out.status.code(), report, file)
    };
    let fired = |report: &serde_json::Value| -> Vec<(String, u64, String)> {
        report["diagnostics"]["rules"]
            .as_array()
            .expect("the rules that fired")
            .iter()
            .map(|rule| {
                (
                    rule["id"].as_str().unwrap().to_string(),
                    rule["count"].as_u64().unwrap(),
                    rule["severity"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let rule = |report: &serde_json::Value, id: &str| -> serde_json::Value {
        report["diagnostics"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["id"] == id)
            .unwrap_or_else(|| panic!("{id} did not fire: {}", report["diagnostics"]))
            .clone()
    };

    // as it is, the fixture declares one thing in every frame
    let (code, report) = {
        let out = oadec(&["verify", "--json", source.to_str().unwrap()]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), report)
    };
    assert_eq!(code, Some(0));
    assert!(fired(&report).is_empty(), "{}", report["diagnostics"]);
    let p = &report["extra"]["protection"];
    assert_eq!(p["containers"], count, "{p}");
    assert_eq!(p["key_ids"], serde_json::json!({ "0": count }), "{p}");
    assert_eq!(p["changes"], 0, "{p}");

    // the key identifier is the three bits behind the two of the version
    let (code, report, file) = verify("key.mlp", &|frame| frame[0] |= 5 << 3);
    assert_eq!(code, Some(0), "{}", report["diagnostics"]);
    let p = &report["extra"]["protection"];
    assert_eq!(
        p["key_ids"],
        serde_json::json!({ "0": count - 1, "5": 1 }),
        "{p}"
    );
    assert_eq!(p["changes"], 2, "into the frame and out of it: {p}");
    assert_eq!(
        fired(&report),
        [("evo.protection_changed".to_string(), 2, "info".to_string())]
    );
    let changed = rule(&report, "evo.protection_changed");
    assert_eq!(changed["first"]["unit"], unit, "{changed}");
    assert_eq!(changed["last"]["unit"], next_unit, "{changed}");
    assert_eq!(
        changed["first_message"],
        "key_id 5, protection words of 1 and 0 bytes"
    );
    assert!(changed["legacy_counter"].is_null(), "{changed}");
    assert_eq!(report["diagnostics"]["worst"], "info");
    let path = file.to_str().unwrap();
    assert_eq!(
        oadec(&["verify", "--fail-on", "info", path]).status.code(),
        Some(7)
    );
    assert_eq!(
        oadec(&["verify", "--fail-on", "warning", path])
            .status
            .code(),
        Some(0)
    );
    let decoded = oadec(&[
        "decode",
        path,
        "-p",
        "2",
        "--format",
        "pcm",
        "-o",
        dir.join("key.pcm").to_str().unwrap(),
    ]);
    assert_eq!(decoded.status.code(), Some(0), "{}", stderr(&decoded));

    // another syntax version is not another protection
    let (code, report, _) = verify("version.mlp", &|frame| frame[0] |= 1 << 6);
    assert_eq!(code, Some(0), "{}", report["diagnostics"]);
    let p = &report["extra"]["protection"];
    assert_eq!(
        p["versions"],
        serde_json::json!({ "0": count - 1, "1": 1 }),
        "{p}"
    );
    assert_eq!(p["changes"], 0, "{p}");
    assert_eq!(
        fired(&report),
        [("evo.syntax_version".to_string(), 1, "info".to_string())]
    );
    let version = rule(&report, "evo.syntax_version");
    assert_eq!(version["first"]["unit"], unit, "{version}");
    assert_eq!(version["first_message"], "evo_version 1");

    // The two codes of the lengths stand before the words. No primary word
    // and a secondary word of eight bits is as long as what the frame had,
    // so nothing else of the frame moves; 00 for the primary length is the
    // code the table reserves.
    let codes = declared.protection.bits_offset - 4;
    let (code, report, _) = verify("reserved.mlp", &|frame| {
        for (i, bit) in [false, false, false, true].into_iter().enumerate() {
            let p = codes + i;
            let mask = 0x80u8 >> (p % 8);
            if bit {
                frame[p / 8] |= mask;
            } else {
                frame[p / 8] &= !mask;
            }
        }
    });
    assert_eq!(code, Some(0), "a warning: {}", report["diagnostics"]);
    let p = &report["extra"]["protection"];
    assert_eq!(p["reserved_primary_code"], 1, "{p}");
    assert_eq!(
        p["primary_bytes"],
        serde_json::json!({ "0": 1, "1": count - 1 }),
        "{p}"
    );
    assert_eq!(
        p["secondary_bytes"],
        serde_json::json!({ "0": count - 1, "1": 1 }),
        "{p}"
    );
    assert_eq!(
        fired(&report),
        [
            (
                "evo.protection_reserved".to_string(),
                1,
                "warning".to_string()
            ),
            ("evo.protection_changed".to_string(), 2, "info".to_string()),
        ]
    );
    let reserved = rule(&report, "evo.protection_reserved");
    assert_eq!(reserved["first"]["unit"], unit, "{reserved}");
    assert_eq!(
        reserved["first_message"],
        "primary protection length coded 00"
    );
    assert_eq!(report["diagnostics"]["worst"], "warning");
    std::fs::remove_dir_all(&dir).ok();
}

/// A bit the description reserves is one a parser ignores, as the
/// description says a parser should: the stream decodes to the samples it
/// decoded to. `verify` says that the bit is set, at its access unit and as
/// information, and the census counts it under the field it belongs to. The
/// bits are those of the first access unit of the fixture, which carries a
/// major sync and, in the first block of its first segment, a restart
/// header; each is set in a copy and the checksums over it put right.
#[test]
fn a_reserved_bit_is_filed_and_changes_no_sample() {
    let dir = temp("reserved-bits");
    let source = fixture("authored-scene.mlp");
    let sound = std::fs::read(&source).unwrap();
    let all = units(&source);
    let (unit, au) = &all[0];
    assert!(
        au.major_sync.is_some(),
        "the stream begins with a major sync"
    );
    // The unit: four bytes of header, then the major sync, which is the
    // format sync (4 bytes), `format_info` (4), the signature (2), the flags
    // (2), sixteen reserved bits, the peak data rate (2), the count of
    // substreams with `extended_substream_info` (1), `substream_info` (1)
    // and the channel meaning.
    let base = unit.offset as usize * 8;
    // The first segment begins with a block that has a header (1 bit) with
    // a restart header in it (1 bit): the sync word (14 bits), the output
    // timing (16), three channel numbers (12), the dither shift (4) and seed
    // (23), three limits (14), the repeat of one (5), the flag of the check
    // (1), the check (8) and `hires_output_timing` (1); then two reserved
    // bits, the bit of a heavy dynamic range control, and the twelve of its
    // update.
    let restart = (unit.offset as usize + au.segments_start) * 8 + 2;
    let after_timing_flag = restart + 14 + 16 + 12 + 4 + 23 + 14 + 5 + 1 + 8 + 1;

    let pcm_of = |file: &Path| {
        let out = dir.join("decoded.pcm");
        let run = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "-p",
            "2",
            "--format",
            "pcm",
            "-o",
            out.to_str().unwrap(),
        ]);
        assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
        std::fs::read(&out).unwrap()
    };
    let samples = pcm_of(&source);

    // what the census calls the field: per substream for a restart header,
    // and by its number for a bit of `flags`
    let counted = |report: &serde_json::Value, field: &str| -> u64 {
        let sync = &report["census"]["major_sync"];
        if let Some(name) = field.strip_prefix("restart.") {
            report["census"]["substreams"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["restart"][name].as_u64().unwrap())
                .sum()
        } else if let Some(bit) = field.strip_prefix("flag_bits.") {
            sync["flag_bits"][bit].as_u64().unwrap()
        } else {
            sync[field].as_u64().unwrap()
        }
    };
    let cases: [(&str, usize, &str, &str, &str); 11] = [
        (
            "the last bit of flags",
            base + 14 * 8 + 15,
            "sync.reserved_bits",
            "flag_bits.0",
            "flags 0x0001",
        ),
        (
            "the bit of flags that marks the FBB syntax",
            base + 14 * 8 + 1,
            "sync.reserved_bits",
            "flag_bits.14",
            "flags 0x4000",
        ),
        (
            "a low bit of substream_info",
            base + 21 * 8 + 7,
            "sync.reserved_bits",
            "substream_info_reserved_nonzero",
            "substream_info 0b01",
        ),
        (
            "the last of the sixteen reserved bits",
            base + 16 * 8 + 15,
            "sync.reserved_bits",
            "reserved_nonzero",
            "reserved 0x0001",
        ),
        (
            "a bit of format_info nothing reads",
            base + 8 * 8 + 7,
            "sync.reserved_bits",
            "format_info_reserved_nonzero",
            "format_info 0b01",
        ),
        (
            "an upper bit of extended_substream_info",
            base + 20 * 8 + 5,
            "sync.reserved_bits",
            "extended_substream_info_upper",
            "extended_substream_info 0b01",
        ),
        (
            "the first reserved bit of the channel meaning",
            base + 22 * 8 + 9,
            "sync.channel_meaning_reserved",
            "channel_meaning_reserved",
            "the bit after 8ch_control_enabled",
        ),
        (
            "the second reserved bit of the channel meaning",
            base + 22 * 8 + 62,
            "sync.channel_meaning_reserved",
            "channel_meaning_reserved",
            "the bit before extra_channel_meaning_present",
        ),
        (
            "a reserved bit of the restart header",
            after_timing_flag + 1,
            "restart.reserved_bits",
            "restart.reserved_nonzero",
            "reserved 0b01",
        ),
        (
            "the bit of a heavy DRC the stream does not announce",
            after_timing_flag + 2,
            "restart.reserved_bits",
            "restart.unannounced_heavy_drc_bit",
            "heavy_drc_present without flag 13",
        ),
        (
            "the last of the twelve bits of the update it does not carry",
            after_timing_flag + 3 + 11,
            "restart.reserved_bits",
            "restart.heavy_drc_unused_nonzero",
            "0x001 where a heavy DRC update would stand",
        ),
    ];
    for (what, bit, rule, field, says) in cases {
        let mut bytes = sound.clone();
        assert_eq!(
            bytes[bit / 8] & (0x80 >> (bit % 8)),
            0,
            "{what}: clear in the fixture"
        );
        bytes[bit / 8] |= 0x80 >> (bit % 8);
        let (repaired, _) = oadec_truehd::repair_stream(&mut bytes);
        assert!(repaired.any(), "{what}: a checksum over the bit");
        let file = dir.join("reserved.mlp");
        std::fs::write(&file, &bytes).unwrap();
        let out = oadec(&["verify", "--json", "--census", file.to_str().unwrap()]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{what}: {e}: {}", stderr(&out)));
        assert_eq!(
            out.status.code(),
            Some(0),
            "{what}: {}",
            report["diagnostics"]
        );
        let rules = report["diagnostics"]["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 1, "{what}: {}", report["diagnostics"]);
        let fired = &rules[0];
        assert_eq!(fired["id"], rule, "{what}");
        assert_eq!(fired["severity"], "info", "{what}");
        assert_eq!(fired["count"], 1, "{what}: {fired}");
        assert_eq!(fired["first"]["unit"], 0, "{what}: {fired}");
        assert_eq!(fired["first_message"], says, "{what}");
        assert!(fired["legacy_counter"].is_null(), "{what}: {fired}");
        assert_eq!(
            counted(&report, field),
            1,
            "{what}: the census under {field}"
        );
        assert_eq!(
            oadec(&["verify", "--fail-on", "info", file.to_str().unwrap()])
                .status
                .code(),
            Some(7),
            "{what}"
        );
        assert!(pcm_of(&file) == samples, "{what}: the samples moved");
    }
    // The bit that marks the FBB syntax is that syntax's own: of the FBB
    // fixture, which sets it in every major sync, nothing is filed.
    let fbb = fixture("mlp-stereo-44k.mlp");
    let out = oadec(&["verify", "--json", "--census", fbb.to_str().unwrap()]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", report["diagnostics"]);
    assert_eq!(report["diagnostics"]["rules"], serde_json::json!([]));
    assert_eq!(
        counted(&report, "flag_bits.14"),
        report["census"]["major_sync"]["fbb_major_syncs"]
            .as_u64()
            .unwrap()
    );
    assert!(counted(&report, "flag_bits.14") > 0);
    // and the fixture, which sets none of them, has nothing filed
    let out = oadec(&["verify", "--json", "--census", source.to_str().unwrap()]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["diagnostics"]["rules"], serde_json::json!([]));
    for field in [
        "flag_bits.0",
        "flag_bits.14",
        "reserved_nonzero",
        "format_info_reserved_nonzero",
        "extended_substream_info_upper",
        "substream_info_reserved_nonzero",
        "channel_meaning_reserved",
        "restart.reserved_nonzero",
        "restart.unannounced_heavy_drc_bit",
        "restart.heavy_drc_unused_nonzero",
    ] {
        assert_eq!(counted(&report, field), 0, "{field}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The first bit of `flags` says that the delay through the decoder buffer
/// is one value "for the entire duration" of the stream (Dolby, Table 12).
/// No stream at hand sets it, so it is set here in copies of two that could
/// not be further apart about it: the fixture Dolby's encoder wrote moves its
/// delay 1 042 times in 2 400 access units, and the one FFmpeg's encoder
/// wrote holds it at one frame. `verify` holds a stream to what the major
/// sync in force says, each unit against the one before it, as information;
/// no sample moves. The counts are those `delay_oracle.py` of the evidence
/// gets from the timing fields alone.
#[test]
fn a_delay_said_to_be_constant_is_held_to_it() {
    let dir = temp("constant-delay");
    // `flags` is bytes 14 and 15 of a unit with a major sync; `early` moves
    // the input timing of one unit, bytes 2 and 3 of it, a sample back
    let copy = |source: &Path, said_in: &dyn Fn(usize) -> bool, early: Option<usize>| {
        let mut bytes = std::fs::read(source).unwrap();
        let all = units(source);
        let mut nth = 0;
        for (unit, au) in &all {
            if au.major_sync.is_none() {
                continue;
            }
            if said_in(nth) {
                let at = unit.offset as usize + 14;
                assert_eq!(bytes[at] & 0x80, 0, "clear in the fixture");
                bytes[at] |= 0x80;
            }
            nth += 1;
        }
        if let Some(index) = early {
            let (unit, au) = &all[index];
            assert!(au.major_sync.is_none());
            let at = unit.offset as usize + 2;
            let timing = u16::from_be_bytes([bytes[at], bytes[at + 1]]).wrapping_sub(1);
            bytes[at..at + 2].copy_from_slice(&timing.to_be_bytes());
        }
        let (repaired, _) = oadec_truehd::repair_stream(&mut bytes);
        assert!(repaired.any(), "a checksum over what was changed");
        let file = dir.join(format!(
            "said.{}",
            source.extension().unwrap().to_str().unwrap()
        ));
        std::fs::write(&file, &bytes).unwrap();
        file
    };
    let report_of = |file: &Path| {
        let out = oadec(&["verify", "--json", file.to_str().unwrap()]);
        let report: serde_json::Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stderr(&out)));
        assert_eq!(out.status.code(), Some(0), "{}", report["diagnostics"]);
        report
    };
    // (count, first unit, last unit, first message) of the one rule that fired
    let fired = |report: &serde_json::Value| -> Vec<(u64, u64, u64, String)> {
        report["diagnostics"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| {
                assert_eq!(rule["id"], "buffer.latency_not_constant", "{rule}");
                assert_eq!(rule["severity"], "info", "{rule}");
                assert!(rule["legacy_counter"].is_null(), "{rule}");
                (
                    rule["count"].as_u64().unwrap(),
                    rule["first"]["unit"].as_u64().unwrap(),
                    rule["last"]["unit"].as_u64().unwrap(),
                    rule["first_message"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let pcm_of = |file: &Path| {
        let out = dir.join("decoded.pcm");
        let run = oadec(&[
            "decode",
            file.to_str().unwrap(),
            "-p",
            "0",
            "--format",
            "pcm",
            "-o",
            out.to_str().unwrap(),
        ]);
        assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
        std::fs::read(&out).unwrap()
    };
    let declared = |file: &Path| {
        let out = oadec(&["info", "--json", file.to_str().unwrap()]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let text = String::from_utf8(oadec(&["info", file.to_str().unwrap()]).stdout).unwrap();
        let line = text
            .lines()
            .any(|l| l == "Buffer delay:     constant, the major sync says (flags bit 15)");
        (report["constant_delay_declared"] == true, line)
    };

    // the stream of Dolby's encoder: said in every major sync
    let moving = fixture("authored-scene.mlp");
    assert!(fired(&report_of(&moving)).is_empty());
    assert_eq!(declared(&moving), (false, false));
    let file = copy(&moving, &|_| true, None);
    assert_eq!(
        fired(&report_of(&file)),
        [(
            1042,
            1,
            2399,
            "40 samples in the buffer, 115 the unit before".to_string()
        )]
    );
    assert_eq!(declared(&file), (true, true));
    let path = file.to_str().unwrap();
    assert_eq!(
        oadec(&["verify", "--fail-on", "info", path]).status.code(),
        Some(7)
    );
    assert_eq!(
        oadec(&["verify", "--fail-on", "warning", path])
            .status
            .code(),
        Some(0)
    );
    assert!(pcm_of(&file) == pcm_of(&moving), "the samples moved");
    // said in the first major sync alone: the units up to the second, which
    // is at unit 125 and says nothing of the kind, are held to it
    let file = copy(&moving, &|nth| nth == 0, None);
    assert_eq!(
        fired(&report_of(&file)),
        [(
            4,
            1,
            124,
            "40 samples in the buffer, 115 the unit before".to_string()
        )]
    );
    assert!(pcm_of(&file) == pcm_of(&moving), "the samples moved");

    // the stream of FFmpeg's encoder keeps what the bit says
    let still = fixture("truehd-20-44k.thd");
    let file = copy(&still, &|_| true, None);
    assert!(fired(&report_of(&file)).is_empty());
    assert_eq!(declared(&file), (true, true));
    assert!(pcm_of(&file) == pcm_of(&still), "the samples moved");
    // until one unit arrives a sample early: its delay is 41, and that of
    // the unit after it 40 again
    let file = copy(&still, &|_| true, Some(5));
    assert_eq!(
        fired(&report_of(&file)),
        [(
            2,
            5,
            6,
            "41 samples in the buffer, 40 the unit before".to_string()
        )]
    );
    // which a stream that says nothing may do
    let file = copy(&still, &|_| false, Some(5));
    assert!(fired(&report_of(&file)).is_empty());
    assert_eq!(declared(&file), (false, false));

    // The description is of the FBA syntax. An FBB major sync is not read
    // for the bit, whatever the delay does.
    let fbb = fixture("mlp-stereo-44k.mlp");
    let file = copy(&fbb, &|_| true, Some(5));
    assert!(fired(&report_of(&file)).is_empty());
    assert_eq!(declared(&file), (false, false));
    std::fs::remove_dir_all(&dir).ok();
}

/// `format_info` carries a modifier for each of the three channel
/// presentations and a type for two of them, and nothing in a decode depends
/// on any: they say what the channels hold. `info` says them as coded and
/// with the meaning the description gives. Here every major sync of the
/// fixture is given three modifiers that differ from one another, and the
/// type of the six-channel presentation: 2ch 01, which is Lt/Rt; 6ch 10,
/// which of five channels and a half with surrounds is Surround EX; 8ch 11,
/// which of a presentation with back channels is nothing.
#[test]
fn info_says_the_channel_modifiers_as_coded_and_as_meant() {
    let dir = temp("modifiers");
    let source = fixture("authored-scene.mlp");
    let mut bytes = std::fs::read(&source).unwrap();
    let mut major_syncs = 0;
    for (unit, au) in units(&source) {
        if au.major_sync.is_none() {
            continue;
        }
        // `format_info` is bytes 8 to 11 of the unit: the rate (4 bits), the
        // two types, two reserved bits; then the modifier of two channels,
        // that of six, the assignment of six (5 bits), the modifier of eight
        // and the assignment of eight (13 bits)
        let at = unit.offset as usize + 8;
        bytes[at] |= 0x08;
        bytes[at + 1] = (bytes[at + 1] & 0x0F) | (1 << 6) | (2 << 4);
        bytes[at + 2] |= 3 << 5;
        major_syncs += 1;
    }
    assert_eq!(major_syncs, 22);
    let (repaired, _) = oadec_truehd::repair_stream(&mut bytes);
    assert!(repaired.major_sync_crc);
    let file = dir.join("modifiers.mlp");
    std::fs::write(&file, &bytes).unwrap();
    let path = file.to_str().unwrap();

    let json_of = |path: &str| -> serde_json::Value {
        let out = oadec(&["info", "--json", path]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let line_of = |path: &str| -> String {
        let text = String::from_utf8(oadec(&["info", path]).stdout).unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("Channel modifiers:"))
            .collect();
        assert_eq!(lines.len(), 1, "{text}");
        lines[0].to_string()
    };
    let presentations =
        |report: &serde_json::Value| -> Vec<(serde_json::Value, serde_json::Value)> {
            report["presentations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p["modifier"].clone(), p["modifier_meaning"].clone()))
                .collect()
        };
    use serde_json::{Value::Null, json};

    // the fixture as its encoder wrote it
    let report = json_of(source.to_str().unwrap());
    assert_eq!(
        report["format_info"],
        json!({
            "sampling_frequency_code": 0,
            "sixch_multichannel_type": false,
            "eightch_multichannel_type": false,
            "twoch_channel_modifier": 0,
            "sixch_channel_modifier": 1,
            "sixch_channel_assignment": 0b0_1111,
            "eightch_channel_modifier": 0,
            "eightch_channel_assignment": 0b100_1111,
        })
    );
    assert_eq!(
        presentations(&report),
        [
            (json!(0), json!("stereo")),
            (
                json!(1),
                json!("not Surround EX, Pro Logic IIx or Pro Logic IIz encoded")
            ),
            (json!(0), Null),
            (Null, Null),
        ]
    );
    assert_eq!(
        line_of(source.to_str().unwrap()),
        "Channel modifiers: 2ch 0 (stereo), 6ch 1 (not Surround EX, Pro Logic IIx or Pro Logic IIz encoded), 8ch 0"
    );

    // and with the fields set
    let report = json_of(path);
    assert_eq!(
        report["format_info"],
        json!({
            "sampling_frequency_code": 0,
            "sixch_multichannel_type": true,
            "eightch_multichannel_type": false,
            "twoch_channel_modifier": 1,
            "sixch_channel_modifier": 2,
            "sixch_channel_assignment": 0b0_1111,
            "eightch_channel_modifier": 3,
            "eightch_channel_assignment": 0b100_1111,
        })
    );
    assert_eq!(
        presentations(&report),
        [
            (json!(1), json!("Lt/Rt")),
            (json!(2), json!("Surround EX or Pro Logic IIx encoded")),
            (json!(3), Null),
            (Null, Null),
        ]
    );
    assert_eq!(
        line_of(path),
        "Channel modifiers: 2ch 1 (Lt/Rt), 6ch 2 (Surround EX or Pro Logic IIx encoded), 8ch 3"
    );
    // nothing is filed of them, and they move no sample
    let out = oadec(&["verify", "--json", path]);
    let verified: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", verified["diagnostics"]);
    assert_eq!(verified["diagnostics"]["rules"], json!([]));
    let pcm_of = |path: &str| {
        let out = dir.join("decoded.pcm");
        let run = oadec(&[
            "decode",
            path,
            "-p",
            "2",
            "--format",
            "pcm",
            "-o",
            out.to_str().unwrap(),
        ]);
        assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
        std::fs::read(&out).unwrap()
    };
    assert!(pcm_of(path) == pcm_of(source.to_str().unwrap()));

    // an FBB major sync has other fields in the place of `format_info`
    let fbb = fixture("mlp-stereo-44k.mlp");
    let report = json_of(fbb.to_str().unwrap());
    assert_eq!(report["format_info"], Null);
    assert!(
        presentations(&report)
            .iter()
            .all(|(code, meaning)| code.is_null() && meaning.is_null())
    );
    let text = String::from_utf8(oadec(&["info", fbb.to_str().unwrap()]).stdout).unwrap();
    assert!(!text.contains("Channel modifiers"), "{text}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The stream of the test below: the fixture with the Evolution frame in
/// the middle of the stream cut in its protection word, as that test tells,
/// written to `cut.mlp` in `dir`; and the access unit of the frame.
fn evolution_frame_cut_in_its_protection_word(
    dir: &std::path::Path,
) -> (usize, std::path::PathBuf) {
    let source = fixture("authored-scene.mlp");
    let sound = std::fs::read(&source).unwrap();
    let frames: Vec<(usize, usize, Vec<u8>)> = units(&source)
        .iter()
        .enumerate()
        .filter_map(|(i, (unit, au))| {
            let frame = au.extra.as_ref()?.evolution_frame()?;
            Some((
                i,
                unit.offset as usize + au.segments_end() + 4,
                frame.to_vec(),
            ))
        })
        .collect();
    let (unit, at, frame) = frames[frames.len() / 2].clone();
    assert_eq!(&sound[at..at + frame.len()], frame.as_slice());
    let declared = oadec_emdf::container::parse_evolution(&frame).unwrap();
    assert_eq!(
        (
            declared.protection.primary_code,
            declared.protection.secondary_code
        ),
        (1, 0)
    );
    let words = declared.protection.bits_offset;
    assert!(
        frame.len() * 8 < words + 32,
        "the frame ends before a word of 32 bits would"
    );
    // the two bits of the primary length stand four bits in front of the word
    let mut bytes = sound.clone();
    let codes = 8 * at + words - 4;
    for (i, bit) in [true, false].into_iter().enumerate() {
        let p = codes + i;
        let mask = 0x80u8 >> (p % 8);
        if bit {
            bytes[p / 8] |= mask;
        } else {
            bytes[p / 8] &= !mask;
        }
    }
    let (repaired, _) = oadec_truehd::repair_stream(&mut bytes);
    assert!(repaired.any(), "the parity of the extra data");
    let file = dir.join("cut.mlp");
    std::fs::write(&file, &bytes).unwrap();
    (unit, file)
}

/// An Evolution frame whose data ends inside its protection word: the
/// fixture's frame in the middle of the stream, with its primary length
/// coded 10, a word of 32 bits, where the fixture writes 01, a word of 8
/// (ETSI TS 102 366 clause H.2.2.4.1, Table H.2.5; the Evolution syntax
/// itself is class K, no public standard prints it). The frame ends where
/// its 8-bit word did, so the longer word is cut and the payloads before
/// it are whole. Before round 7 the frame did not open and was filed as
/// `evo.container`; round 7 files it as `evo.protection_truncated`, an
/// error (plan K6), at its access unit, and not as `evo.container`. The
/// verdict is the one it was, exit 7.
#[test]
fn an_evolution_frame_cut_in_its_protection_word_is_named_as_such() {
    let dir = temp("evo-protection-cut");
    let (unit, file) = evolution_frame_cut_in_its_protection_word(&dir);
    let out = oadec(&["verify", "--json", file.to_str().unwrap()]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(7), "{}", report["diagnostics"]);
    let rules = report["diagnostics"]["rules"]
        .as_array()
        .expect("the rules that fired");
    assert!(
        !rules.iter().any(|rule| rule["id"] == "evo.container"),
        "the frame is there and its payloads are whole: {}",
        report["diagnostics"]
    );
    let cut = rules
        .iter()
        .find(|rule| rule["id"] == "evo.protection_truncated")
        .unwrap_or_else(|| {
            panic!(
                "evo.protection_truncated did not fire: {}",
                report["diagnostics"]
            )
        });
    assert_eq!(cut["severity"], "error");
    assert_eq!(cut["count"], 1);
    assert_eq!(cut["first"]["unit"], unit, "{cut}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The frame cut in its protection word is counted where it was counted
/// before it had a name of its own: under `evolution_container_errors`,
/// once, as `decode` counts the same frame (the Evolution frame does not
/// parse, `oadec_truehd::decoder`), and it damages the object metadata of
/// its unit, the region `verify` gave it when it was `evo.container`.
/// Reports only gain (round 7 fix, P2).
#[test]
fn an_evolution_frame_cut_in_its_protection_word_is_counted_as_decode_counts_it() {
    let dir = temp("evo-protection-cut-counted");
    let (unit, file) = evolution_frame_cut_in_its_protection_word(&dir);
    let file = file.to_str().unwrap();
    let out = oadec(&["verify", "--json", file]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(7), "{}", report["diagnostics"]);
    let counted = report["failures"]["evolution_container_errors"]
        .as_u64()
        .unwrap();
    assert_eq!(counted, 1, "{}", report["failures"]);
    let wav = dir.join("w.wav");
    let run = oadec(&[
        "decode",
        file,
        "--format",
        "wav",
        "-o",
        wav.to_str().unwrap(),
    ]);
    let err = stderr(&run);
    assert_eq!(run.status.code(), Some(7), "{err}");
    assert!(
        err.contains(&format!("{counted} Evolution container errors")),
        "decode counts what verify counts: {err}"
    );
    let regions = report["diagnostics"]["regions"].as_array().unwrap();
    let region = regions
        .iter()
        .find(|r| r["kind"] == "metadata")
        .unwrap_or_else(|| panic!("no metadata region: {regions:?}"));
    assert_eq!(region["first_unit"], unit, "{region}");
    assert_eq!(region["last_unit"], unit, "{region}");
    assert_eq!(
        region["rules"],
        serde_json::json!(["evo.protection_truncated"])
    );
    std::fs::remove_dir_all(&dir).ok();
}
