//! The calls of `oadec_engine::api` against the commands they are the inside of.
//!
//! For every fixture a call hands back the report the command prints, the
//! verdict the command ends with and the bytes the command writes; a stream
//! handed over in memory is the stream read from its file; and what a command
//! refuses, the call refuses in the same words. And a call prints nothing:
//! a process that makes every one of them writes no byte of its own.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oadec_engine::api::{
    self, Disc, Interpolation, JocOverrides, ObjectOptions, OnError, Order, PcmBytes, PcmFile,
    PcmOptions, Severity, Source, VerifyOptions,
};
use serde_json::Value;

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .output()
        .expect("run oadec")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-api-{tag}-{}", std::process::id()));
    // a run that failed left its directory, and a process number comes round
    // again: what is in it then is not of this run
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A test that fails leaves its directory where it was, and the system hands
/// a process number out again: the directory a test asks for may be there
/// already, with what another run wrote in it. A test that then counts what
/// a refused command left behind counts that, and fails for it. So the
/// directory a test is given is empty, whatever was there.
#[test]
fn a_directory_an_earlier_run_left_is_given_empty() {
    let dir = temp("left-behind");
    std::fs::write(dir.join("out.pcm"), b"of an earlier run").unwrap();
    let again = temp("left-behind");
    assert_eq!(again, dir);
    let left: Vec<_> = std::fs::read_dir(&again)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    std::fs::remove_dir_all(&again).ok();
    assert!(left.is_empty(), "the directory came with {left:?} in it");
}

/// Every stream among the fixtures, by name.
fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("the fixtures")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("thd" | "mlp" | "ec3")
            )
        })
        .collect();
    found.sort();
    assert_eq!(found.len(), 10, "{found:?}");
    found
}

fn is_ac3(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "ec3")
}

#[test]
fn metadata_only_damf_matches_the_full_decode_and_never_opens_the_audio() {
    let dir = temp("metadata-only");
    for stream in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixtures()
            .into_iter()
            .find(|p| p.ends_with(stream))
            .unwrap();
        let base = dir.join("scene");
        let args = [
            "decode",
            "--format",
            "damf",
            "-o",
            base.to_str().unwrap(),
            input.to_str().unwrap(),
        ];
        let full = oadec(&args);
        assert!(full.status.success(), "{stream}: {}", text(&full.stderr));
        let metadata = ["scene.atmos", "scene.atmos.metadata"];
        let expected = metadata.map(|name| std::fs::read(dir.join(name)).unwrap());
        let audio = dir.join("scene.atmos.audio");
        std::fs::remove_file(&audio).unwrap();
        for bytes in [None, Some(b"keep this audio".as_slice())] {
            if let Some(bytes) = bytes {
                std::fs::write(&audio, bytes).unwrap();
            }
            for name in metadata {
                std::fs::remove_file(dir.join(name)).unwrap();
            }
            let mut silent = args.to_vec();
            silent.push("--metadata-only");
            let out = oadec(&silent);
            assert!(out.status.success(), "{stream}: {}", text(&out.stderr));
            assert_eq!(
                metadata.map(|name| std::fs::read(dir.join(name)).unwrap()),
                expected
            );
            assert_eq!(std::fs::read(&audio).ok().as_deref(), bytes);
            assert_eq!(damf_frames(&out.stderr), damf_frames(&full.stderr));
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

fn damf_frames(stderr: &[u8]) -> u64 {
    text(stderr)
        .lines()
        .find_map(|line| {
            let (_, summary) = line.split_once(": ")?;
            let (frames, _) = summary.split_once(" frames x ")?;
            (line.starts_with("DAMF")).then(|| frames.parse().unwrap())
        })
        .expect("DAMF frames")
}

#[test]
fn metadata_only_damf_uses_the_input_guard_and_rolls_back_only_its_files() {
    let dir = temp("metadata-output-guard");
    let base = dir.join("scene");
    let header = dir.join("scene.atmos");
    let metadata = dir.join("scene.atmos.metadata");
    let audio = dir.join("scene.atmos.audio");
    for stream in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixtures()
            .into_iter()
            .find(|p| p.ends_with(stream))
            .unwrap();
        let bytes = std::fs::read(input).unwrap();
        let decode = |input: &Path| {
            oadec(&[
                "decode",
                "--format",
                "damf",
                "--metadata-only",
                "-o",
                base.to_str().unwrap(),
                input.to_str().unwrap(),
            ])
        };
        std::fs::write(&header, &bytes).unwrap();
        let refused = decode(&header);
        assert!(!refused.status.success());
        assert!(text(&refused.stderr).contains("input"));
        assert_eq!(std::fs::read(&header).unwrap(), bytes);
        assert!(!metadata.exists());
        std::fs::remove_file(&header).unwrap();

        // The audio file can itself be the input, and survives a failed open
        // of the metadata file after the header has been written.
        std::fs::write(&audio, &bytes).unwrap();
        std::fs::create_dir(&metadata).unwrap();
        let failed = decode(&audio);
        assert!(!failed.status.success());
        assert!(!header.exists());
        assert!(metadata.is_dir());
        std::fs::remove_dir(&metadata).unwrap();
        std::fs::hard_link(&audio, &header).unwrap();
        std::fs::hard_link(&audio, &metadata).unwrap();
        // Use a separate input here: the earlier case already exercised the
        // refusal of aliases of a named input.
        let input = dir
            .join("input")
            .with_extension(stream.split('.').next_back().unwrap());
        std::fs::write(&input, &bytes).unwrap();
        let wrote = decode(&input);
        assert!(wrote.status.success(), "{}", text(&wrote.stderr));
        assert_eq!(std::fs::read(&audio).unwrap(), bytes);
        std::fs::remove_file(&input).unwrap();
        std::fs::remove_file(&header).unwrap();
        std::fs::remove_file(&metadata).unwrap();
        let wrote = decode(&audio);
        assert!(wrote.status.success(), "{}", text(&wrote.stderr));
        assert_eq!(std::fs::read(&audio).unwrap(), bytes);
        assert!(header.is_file() && metadata.is_file());
        std::fs::remove_file(&header).unwrap();
        std::fs::remove_file(&metadata).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_object_decode_call_refuses_to_overwrite_its_input() {
    let dir = temp("object-call-input-guard");
    let base = dir.join("film");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let fixture = fixtures().into_iter().find(|p| p.ends_with(name)).unwrap();
        let bytes = std::fs::read(fixture).unwrap();
        for suffix in ["atmos", "atmos.metadata", "atmos.audio"] {
            let input = dir.join(format!("film.{suffix}"));
            std::fs::write(&input, &bytes).unwrap();
            let refused = api::decode_objects(
                &Source::file(&input),
                &base,
                &api::ObjectOptions::default(),
                &mut Vec::new(),
            );
            assert!(refused.is_err(), "{name} as film.{suffix}");
            assert_eq!(std::fs::read(&input).unwrap(), bytes, "film.{suffix}");
            std::fs::remove_file(&input).unwrap();
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn metadata_only_keeps_a_file_closed_to_writing() {
    let dir = temp("metadata-read-only");
    let metadata = dir.join("scene.atmos.metadata");
    let fixture = fixtures()
        .into_iter()
        .find(|p| p.ends_with("authored-scene.mlp"))
        .unwrap();
    let source = Source::memory("scene", std::fs::read(fixture).unwrap());
    std::fs::write(&metadata, b"kept").unwrap();
    let open = std::fs::metadata(&metadata).unwrap().permissions();
    let mut closed = open.clone();
    closed.set_readonly(true);
    std::fs::set_permissions(&metadata, closed).unwrap();
    // a user the permission does not bind, such as root, can still write
    let bound = std::fs::File::options()
        .write(true)
        .open(&metadata)
        .is_err();
    let result = api::decode_objects(
        &source,
        &dir.join("scene"),
        &api::ObjectOptions {
            metadata_only: true,
            ..api::ObjectOptions::default()
        },
        &mut Vec::new(),
    );
    if bound {
        assert!(result.is_err());
        assert_eq!(std::fs::read(&metadata).unwrap(), b"kept");
        assert!(!dir.join("scene.atmos").exists());
        std::fs::set_permissions(&metadata, open).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn metadata_only_refuses_other_outputs_before_reading_the_input() {
    for (format, extra, why) in [
        ("adm", vec![], "requires --format damf"),
        ("wav", vec![], "requires --format damf"),
        ("damf", vec!["--render", "7.1"], "without --render"),
        ("damf", vec!["--split-mono"], "--split-mono"),
        ("damf", vec!["--start", "1"], "--start"),
        ("damf", vec!["--on-error", "stop"], "--on-error"),
        (
            "damf",
            vec!["--loss-report", "losses.json"],
            "--loss-report",
        ),
        ("damf", vec!["-o", "-"], "requires a named output base"),
        ("damf", vec!["--joc-compat", "dolby"], "--joc-compat"),
        ("damf", vec!["--no-clip-gain"], "--no-clip-gain"),
        ("damf", vec!["--flat-quadrature"], "--flat-quadrature"),
        ("damf", vec!["--steep-as-printed"], "--steep-as-printed"),
        ("damf", vec!["--no-dither"], "--no-dither"),
        ("damf", vec!["--no-tpnp"], "--no-tpnp"),
        ("damf", vec!["--ecpl-spec"], "--ecpl-spec"),
        (
            "damf",
            vec!["--aht-coupling-fill", "dolby"],
            "--aht-coupling-fill",
        ),
        ("damf", vec!["--joc-lag", "0"], "--joc-lag"),
    ] {
        let mut args = vec![
            "decode",
            "--format",
            format,
            "--metadata-only",
            "missing.thd",
        ];
        if !extra.contains(&"-o") {
            args.extend(["-o", "unused"]);
        }
        args.extend(extra);
        let out = oadec(&args);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.contains("--metadata-only") && stderr.contains(why),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn metadata_only_api_refuses_sound_options() {
    let source = Source::memory(
        "authored-scene.ec3",
        include_bytes!("fixtures/authored-scene.ec3").as_slice(),
    );
    let opts = ObjectOptions {
        metadata_only: true,
        clip_gain: false,
        ..Default::default()
    };
    let error = api::decode_objects(&source, Path::new("unused"), &opts, &mut Vec::new())
        .expect_err("an audio option is refused before reading");
    assert!(error.to_string().contains("--no-clip-gain"), "{error:#}");
    let burst = ObjectOptions {
        clip_gain: true,
        on_burst: Some(oadec_engine::burst::OnBurst::Keep),
        ..opts.clone()
    };
    let truehd = Source::memory(
        "authored-scene.mlp",
        include_bytes!("fixtures/authored-scene.mlp").as_slice(),
    );
    let error = api::decode_objects(&truehd, Path::new("unused"), &burst, &mut Vec::new())
        .expect_err("what is done with a burst is an audio option");
    assert!(error.to_string().contains("--on-burst"), "{error:#}");
    let opts = ObjectOptions {
        clip_gain: true,
        ..opts
    };
    let error = api::decode_objects_with(
        &source,
        Path::new("unused"),
        &opts,
        api::JocCompat::Dolby,
        &mut Vec::new(),
    )
    .expect_err("an explicit compatibility mode is refused");
    assert!(error.to_string().contains("--joc-compat"), "{error:#}");
}

/// A report without what the clock put in it.
fn timeless(mut report: Value) -> Value {
    if let Some(map) = report.as_object_mut() {
        map.remove("seconds");
        map.remove("realtime_factor");
    }
    report
}

/// A report a call handed back, as it reads once it has been printed: a
/// number written out and read in again may come back one step away in its
/// last place, and what a command printed has been through that.
fn as_printed(report: Value) -> Value {
    timeless(serde_json::from_str(&report.to_string()).expect("its own text"))
}

/// The report a command printed with `--json`.
fn printed(out: &Output) -> Value {
    timeless(
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", text(&out.stdout))),
    )
}

/// What a command that failed said: the line after `error: `.
fn complaint(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let said = text(&out.stderr);
    let line = said
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("error: "))
        .unwrap_or_else(|| panic!("no error line in {said:?}"));
    line.to_string()
}

/// A call refuses an option of the other family in the words the command
/// refuses it in, and hands nothing to its sink: the options of the AC-3
/// decoder on a TrueHD stream, a presentation and kept duplicates on a stream
/// of the AC-3 family, and for an object output the readings of the JOC
/// matrices on a stream without JOC.
#[test]
fn a_call_refuses_an_option_of_the_other_family_as_the_command_does() {
    let dir = temp("other-family");
    let scene = |name: &str| {
        fixtures()
            .into_iter()
            .find(|p| p.ends_with(name))
            .expect("the fixture")
    };
    let out_path = dir.join("out.pcm");
    let out = out_path.to_str().unwrap();
    for (stream, options, args) in [
        (
            "authored-scene.mlp",
            PcmOptions {
                core_only: true,
                ..PcmOptions::default()
            },
            vec!["--core-only"],
        ),
        (
            "authored-scene.mlp",
            PcmOptions {
                dither: false,
                ..PcmOptions::default()
            },
            vec!["--no-dither"],
        ),
        (
            "authored-scene.mlp",
            PcmOptions {
                tpnp: false,
                ..PcmOptions::default()
            },
            vec!["--no-tpnp"],
        ),
        (
            "authored-scene.mlp",
            PcmOptions {
                ecpl_full: true,
                ..PcmOptions::default()
            },
            vec!["--ecpl-spec"],
        ),
        (
            "authored-scene.ec3",
            PcmOptions {
                presentation: Some(2),
                ..PcmOptions::default()
            },
            vec!["-p", "2"],
        ),
        (
            "authored-scene.ec3",
            PcmOptions {
                keep_duplicates: true,
                ..PcmOptions::default()
            },
            vec!["--keep-duplicates"],
        ),
    ] {
        let path = scene(stream);
        let mut sink = PcmBytes::default();
        let refused = api::decode_pcm(
            &Source::file(&path),
            &options,
            &mut sink,
            &mut std::io::sink(),
        )
        .expect_err("refused");
        let mut command = vec!["decode", "--format", "pcm", "-o", out];
        command.extend(&args);
        command.push(path.to_str().unwrap());
        assert_eq!(
            complaint(&oadec(&command)),
            format!("{refused:#}"),
            "{stream} {args:?}"
        );
        assert!(sink.bytes.is_empty(), "{stream} {args:?}");
    }

    let base = dir.join("scene");
    let base_name = base.to_str().unwrap();
    for (stream, options, args) in [
        (
            "authored-scene.mlp",
            ObjectOptions {
                clip_gain: false,
                ..ObjectOptions::default()
            },
            vec!["--no-clip-gain"],
        ),
        (
            "authored-scene.mlp",
            ObjectOptions {
                steep_as_printed: true,
                ..ObjectOptions::default()
            },
            vec!["--steep-as-printed"],
        ),
        (
            "authored-scene.mlp",
            ObjectOptions {
                core: oadec_eac3::Options {
                    dither: false,
                    ..oadec_eac3::Options::default()
                },
                ..ObjectOptions::default()
            },
            vec!["--no-dither"],
        ),
        (
            "authored-scene.ec3",
            ObjectOptions {
                keep_duplicates: true,
                ..ObjectOptions::default()
            },
            vec!["--keep-duplicates"],
        ),
    ] {
        let path = scene(stream);
        let refused =
            api::decode_objects(&Source::file(&path), &base, &options, &mut std::io::sink())
                .expect_err("refused");
        let mut command = vec!["decode", "--format", "damf"];
        command.extend(&args);
        command.extend(["-o", base_name, path.to_str().unwrap()]);
        assert_eq!(
            complaint(&oadec(&command)),
            format!("{refused:#}"),
            "{stream} {args:?}"
        );
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "a refusal wrote {left:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A call refuses an option of the other object format as the command does.
/// What a call can tell of an option is its value, so it refuses one that is
/// away from its default; the command refuses one that was given.
#[test]
fn a_call_refuses_an_option_of_the_other_object_format_as_the_command_does() {
    let dir = temp("other-format");
    let path = fixtures()
        .into_iter()
        .find(|p| p.ends_with("authored-scene.mlp"))
        .expect("the fixture");
    let base = dir.join("scene");
    let base_name = base.to_str().unwrap();
    for (options, args) in [
        (
            ObjectOptions {
                dolby_origin_tag: true,
                ..ObjectOptions::default()
            },
            vec!["--format", "damf", "--dolby-origin-tag"],
        ),
        (
            ObjectOptions {
                allow_non_profile_rate: true,
                ..ObjectOptions::default()
            },
            vec!["--format", "damf", "--adm-allow-non-profile-rate"],
        ),
        (
            ObjectOptions {
                interpolation: Interpolation::Real,
                ..ObjectOptions::default()
            },
            vec!["--format", "damf", "--adm-interpolation", "real"],
        ),
        (
            ObjectOptions {
                adm: true,
                fps: "25".to_string(),
                ..ObjectOptions::default()
            },
            vec!["--format", "adm", "--fps", "25"],
        ),
    ] {
        let refused =
            api::decode_objects(&Source::file(&path), &base, &options, &mut std::io::sink())
                .expect_err("refused");
        let mut command = vec!["decode"];
        command.extend(&args);
        command.extend(["-o", base_name, path.to_str().unwrap()]);
        assert_eq!(
            complaint(&oadec(&command)),
            format!("{refused:#}"),
            "{args:?}"
        );
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "a refusal wrote {left:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The same bytes, held in memory under the name of the file.
fn in_memory(path: &Path) -> Source {
    Source::memory(path.display().to_string(), std::fs::read(path).unwrap())
}

#[test]
fn verify_hands_back_the_report_the_command_prints_and_its_verdict() {
    for path in fixtures() {
        let name = path.to_str().unwrap();
        for decode in [false, true] {
            let options = VerifyOptions {
                decode,
                ..VerifyOptions::default()
            };
            let mut args = vec!["verify", "--json"];
            if decode {
                args.push("--decode");
            }
            args.push(name);
            let out = oadec(&args);
            for source in [Source::file(&path), in_memory(&path)] {
                let report = api::verify(&source, &options).expect("verified");
                let exit = if report.clean() { 0 } else { 7 };
                assert_eq!(out.status.code(), Some(exit), "{name}");
                let json = report.json().expect("a report").expect("frames decoded");
                assert_eq!(as_printed(json), printed(&out), "{name}, --decode {decode}");
            }
        }
    }
}

#[test]
fn info_hands_back_the_report_the_command_prints() {
    for path in fixtures() {
        let name = path.to_str().unwrap();
        let out = oadec(&["info", "--json", name]);
        assert_eq!(out.status.code(), Some(0), "{name}");
        for source in [Source::file(&path), in_memory(&path)] {
            let report = api::info(&source).expect("read");
            let json = report.json().expect("a report").expect("frames decoded");
            assert_eq!(as_printed(json), printed(&out), "{name}");
        }
    }
}

#[test]
fn oamd_and_emdf_hand_back_the_reports_the_commands_print() {
    for path in fixtures() {
        let name = path.to_str().unwrap();
        for source in [Source::file(&path), in_memory(&path)] {
            let out = oadec(&["oamd", "--json", name]);
            let report = api::oamd(&source).expect("walked");
            assert_eq!(
                out.status.code(),
                Some(if report.clean() { 0 } else { 7 }),
                "{name}"
            );
            assert_eq!(
                as_printed(report.json().unwrap()),
                printed(&out),
                "{name}: oamd"
            );

            let out = oadec(&["emdf", "--json", name]);
            let report = api::emdf(&source).expect("walked");
            assert_eq!(
                out.status.code(),
                Some(if report.clean() { 0 } else { 7 }),
                "{name}"
            );
            assert_eq!(
                as_printed(report.json().unwrap()),
                printed(&out),
                "{name}: emdf"
            );
        }
    }
}

/// A decode to samples into memory is the file `decode --format pcm` writes,
/// and its verdict the exit code; a presentation the stream does not carry is
/// refused by both in one sentence.
#[test]
fn decode_pcm_writes_the_bytes_the_command_writes() {
    let dir = temp("pcm");
    let mut decoded = 0;
    for path in fixtures() {
        let name = path.to_str().unwrap();
        let presentations: &[Option<usize>] = if is_ac3(&path) {
            &[None]
        } else {
            &[None, Some(0), Some(1), Some(2), Some(3)]
        };
        for &presentation in presentations {
            let out_path = dir.join("out.pcm");
            let _ = std::fs::remove_file(&out_path);
            let p = presentation.map(|p| p.to_string());
            let mut args = vec![
                "decode",
                "--format",
                "pcm",
                "-o",
                out_path.to_str().unwrap(),
            ];
            if let Some(p) = &p {
                args.extend(["-p", p]);
            }
            args.push(name);
            let out = oadec(&args);
            for source in [Source::file(&path), in_memory(&path)] {
                let options = PcmOptions {
                    presentation,
                    ..PcmOptions::default()
                };
                let mut sink = PcmBytes::default();
                let at = format!("{name}, presentation {presentation:?}");
                match api::decode_pcm(&source, &options, &mut sink, &mut std::io::sink()) {
                    Ok(pcm) => {
                        let verdict = pcm.findings().expect("checked").verdict();
                        assert_eq!(
                            out.status.code(),
                            Some(i32::from(verdict.exit_code())),
                            "{at}"
                        );
                        let wrote = std::fs::read(&out_path).expect("the command wrote a file");
                        assert!(!wrote.is_empty(), "{at}");
                        assert!(sink.bytes == wrote, "{at}: other samples");
                        assert!(sink.spec.is_some(), "{at}");
                        decoded += 1;
                    }
                    Err(e) => assert_eq!(complaint(&out), format!("{e:#}"), "{at}"),
                }
            }
        }
    }
    // every fixture decodes at its default, and most presentations asked for
    assert!(decoded >= 2 * 30, "{decoded} decodes compared");
    std::fs::remove_dir_all(&dir).ok();
}

/// A decode to a file through the call is the file the command writes, WAVE
/// header and all, and what it remarks while it runs is what the command
/// says first.
#[test]
fn a_wave_file_and_the_remarks_of_a_decode_are_the_commands() {
    let dir = temp("wav");
    let path = fixtures()
        .into_iter()
        .find(|p| p.ends_with("authored-scene.mlp"))
        .expect("the fixture");
    let name = path.to_str().unwrap();
    // sixteen channels, most of them objects WAVE has no bit for
    let by_command = dir.join("command.wav");
    let out = oadec(&[
        "decode",
        "-p",
        "3",
        "--format",
        "wav",
        "-o",
        by_command.to_str().unwrap(),
        name,
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let by_call = dir.join("call.wav");
    let mut file = PcmFile::create(&by_call, true).expect("created");
    let mut remarks = Vec::new();
    let options = PcmOptions {
        presentation: Some(3),
        ..PcmOptions::default()
    };
    let pcm =
        api::decode_pcm(&Source::file(&path), &options, &mut file, &mut remarks).expect("decoded");
    assert_eq!(pcm.findings().expect("checked").verdict().exit_code(), 0);
    drop(file);
    assert!(std::fs::read(&by_call).unwrap() == std::fs::read(&by_command).unwrap());
    let remarks = text(&remarks);
    assert!(
        remarks.starts_with("warning: WAVE has no channel mask bit for "),
        "{remarks:?}"
    );
    assert!(
        text(&out.stderr).starts_with(&remarks),
        "{}",
        text(&out.stderr)
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The object outputs of a call are the files the command writes, and their
/// verdict its exit code.
#[test]
fn decode_objects_writes_the_files_the_command_writes() {
    let dir = temp("objects");
    for stream in ["authored-scene.mlp", "authored-scene.ec3"] {
        let path = fixtures()
            .into_iter()
            .find(|p| p.ends_with(stream))
            .expect("the fixture");
        let name = path.to_str().unwrap();
        for adm in [false, true] {
            let (by_command, by_call) = (dir.join("command"), dir.join("call"));
            for d in [&by_command, &by_call] {
                let _ = std::fs::remove_dir_all(d);
                std::fs::create_dir_all(d).unwrap();
            }
            let base = by_command.join("scene");
            let out = oadec(&[
                "decode",
                "--format",
                if adm { "adm" } else { "damf" },
                "-o",
                base.to_str().unwrap(),
                name,
            ]);
            let options = ObjectOptions {
                adm,
                ..ObjectOptions::default()
            };
            let mut remarks = Vec::new();
            let written = api::decode_objects(
                &Source::file(&path),
                &by_call.join("scene"),
                &options,
                &mut remarks,
            )
            .expect("written");
            let verdict = written.findings().expect("checked").verdict();
            let at = format!("{stream}, adm {adm}");
            assert_eq!(
                out.status.code(),
                Some(i32::from(verdict.exit_code())),
                "{at}"
            );
            assert!(text(&out.stderr).starts_with(&text(&remarks)), "{at}");
            let mut files: Vec<String> = std::fs::read_dir(&by_command)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            files.sort();
            assert_eq!(files.len(), if adm { 1 } else { 3 }, "{at}: {files:?}");
            for file in files {
                let (a, b) = (by_command.join(&file), by_call.join(&file));
                assert!(
                    std::fs::read(&a).unwrap() == std::fs::read(&b).expect("the call wrote it too"),
                    "{at}: {file} differs"
                );
            }
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// An option that does not apply is refused by a call in the words of the
/// command.
#[test]
fn a_call_refuses_what_the_command_refuses_in_its_words() {
    let dir = temp("refused");
    let path = fixtures()
        .into_iter()
        .find(|p| is_ac3(p))
        .expect("the fixture");
    let name = path.to_str().unwrap();
    let source = Source::file(&path);

    let census = VerifyOptions {
        census: true,
        ..VerifyOptions::default()
    };
    let refused = api::verify(&source, &census).expect_err("refused");
    assert_eq!(
        complaint(&oadec(&["verify", "--census", name])),
        format!("{refused:#}")
    );
    let fifo = dir.join("fifo.csv");
    let fifo_name = fifo.to_str().unwrap();
    // The threshold and the listing limit are the family's since its checks
    // are rules: a call takes them as the command does, and gives the verdict
    // and the report the command gives.
    for (rules, args) in [
        (
            VerifyOptions {
                max_per_rule: Some(3),
                ..VerifyOptions::default()
            },
            ["--max-per-rule", "3"],
        ),
        (
            VerifyOptions {
                fail_on: Some(Severity::Warning),
                ..VerifyOptions::default()
            },
            ["--fail-on", "warning"],
        ),
        (
            VerifyOptions {
                require_disc: vec![Disc::BluRay],
                ..VerifyOptions::default()
            },
            ["--require-disc", "bd"],
        ),
    ] {
        let report = api::verify(&source, &rules).expect("taken");
        let said = oadec(&["verify", "--json", args[0], args[1], name]);
        assert_eq!(said.status.code(), Some(0), "{args:?}");
        assert!(report.clean(), "{args:?}");
        let printed: serde_json::Value = serde_json::from_slice(&said.stdout).expect("JSON");
        let handed = report.json().expect("a report").expect("of a stream");
        assert_eq!(handed["diagnostics"], printed["diagnostics"], "{args:?}");
    }
    for (rules, args) in [
        (
            VerifyOptions {
                trace_fifo: Some(fifo.clone()),
                ..VerifyOptions::default()
            },
            ["--trace-fifo", fifo_name],
        ),
        (
            VerifyOptions {
                require_disc: vec![Disc::DvdAudio],
                ..VerifyOptions::default()
            },
            ["--require-disc", "dvda"],
        ),
    ] {
        let refused = api::verify(&source, &rules).expect_err("refused");
        assert_eq!(
            complaint(&oadec(&["verify", args[0], args[1], name])),
            format!("{refused:#}"),
            "{args:?}"
        );
    }
    assert!(!fifo.exists());

    let out_path = dir.join("out.pcm");
    let out = out_path.to_str().unwrap();
    for (options, args) in [
        (
            PcmOptions {
                start: Some(1.0),
                ..PcmOptions::default()
            },
            ["--start", "1"],
        ),
        (
            PcmOptions {
                on_error: Some(OnError::Stop),
                ..PcmOptions::default()
            },
            ["--on-error", "stop"],
        ),
    ] {
        let mut sink = PcmBytes::default();
        let refused = api::decode_pcm(&source, &options, &mut sink, &mut std::io::sink())
            .expect_err("refused");
        let said = oadec(&[
            "decode", "--format", "pcm", "-o", out, args[0], args[1], name,
        ]);
        assert_eq!(complaint(&said), format!("{refused:#}"), "{args:?}");
        assert!(sink.bytes.is_empty());
        if args[0] == "--start" {
            assert!(
                complaint(&said)
                    .ends_with("it applies to a TrueHD stream with --format pcm, wav, caf or w64"),
                "{}",
                complaint(&said)
            );
        }
    }

    // the object outputs: what measures the JOC decode on a stream without
    // JOC, what a TrueHD decode does with a bad unit on a stream without
    // units, and a file that would claim an authorship it cannot have
    let scene = |name: &str| {
        fixtures()
            .into_iter()
            .find(|p| p.ends_with(name))
            .expect("the fixture")
    };
    let base = dir.join("scene");
    let base_name = base.to_str().unwrap();
    for (stream, options, args) in [
        (
            "authored-scene.mlp",
            ObjectOptions {
                joc: JocOverrides {
                    lag: Some(1),
                    ..JocOverrides::default()
                },
                ..ObjectOptions::default()
            },
            vec!["--format", "damf", "--joc-lag", "1"],
        ),
        (
            "authored-scene.ec3",
            ObjectOptions {
                on_error: Some(OnError::Stop),
                ..ObjectOptions::default()
            },
            vec!["--format", "damf", "--on-error", "stop"],
        ),
        (
            "authored-scene.ec3",
            ObjectOptions {
                adm: true,
                interpolation: Interpolation::Real,
                dolby_origin_tag: true,
                ..ObjectOptions::default()
            },
            vec![
                "--format",
                "adm",
                "--adm-interpolation",
                "real",
                "--dolby-origin-tag",
            ],
        ),
    ] {
        let path = scene(stream);
        let refused =
            api::decode_objects(&Source::file(&path), &base, &options, &mut std::io::sink())
                .expect_err("refused");
        let mut command = vec!["decode"];
        command.extend(&args);
        command.extend(["-o", base_name, path.to_str().unwrap()]);
        assert_eq!(
            complaint(&oadec(&command)),
            format!("{refused:#}"),
            "{args:?}"
        );
    }
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "a refusal wrote {left:?}");

    // and a file that is no stream is no stream to a call either
    let junk = dir.join("junk.bin");
    std::fs::write(&junk, vec![0x5Au8; 4096]).unwrap();
    let junk_name = junk.to_str().unwrap();
    let refused =
        api::verify(&Source::file(&junk), &VerifyOptions::default()).expect_err("no stream");
    assert_eq!(
        complaint(&oadec(&["verify", junk_name])),
        format!("{refused:#}")
    );
    let refused = api::info(&Source::file(&junk)).expect_err("no stream");
    assert_eq!(
        complaint(&oadec(&["info", junk_name])),
        format!("{refused:#}")
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The order of the channels is the caller's to choose, as it is the
/// command's. Eight channels are the ones whose two orders differ: a WAVE
/// file has the back pair in front of the side pair.
#[test]
fn the_order_of_the_channels_is_the_one_asked_for() {
    let dir = temp("order");
    let path = fixtures()
        .into_iter()
        .find(|p| p.ends_with("authored-scene.mlp"))
        .expect("the fixture");
    let name = path.to_str().unwrap();
    let mut wrote = Vec::new();
    for (order, word) in [
        (Order::Interchange, "interchange"),
        (Order::Stream, "stream"),
    ] {
        let out_path = dir.join("out.pcm");
        let out = oadec(&[
            "decode",
            "-p",
            "2",
            "--format",
            "pcm",
            "--order",
            word,
            "-o",
            out_path.to_str().unwrap(),
            name,
        ]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let mut sink = PcmBytes::default();
        let options = PcmOptions {
            presentation: Some(2),
            order,
            ..PcmOptions::default()
        };
        api::decode_pcm(
            &Source::file(&path),
            &options,
            &mut sink,
            &mut std::io::sink(),
        )
        .expect("decoded");
        assert_eq!(sink.spec.expect("a first frame").channels, 8, "{word}");
        assert!(sink.bytes == std::fs::read(&out_path).unwrap(), "{word}");
        wrote.push(sink.bytes);
    }
    assert!(wrote[0] != wrote[1], "the two orders wrote the same bytes");
    std::fs::remove_dir_all(&dir).ok();
}

/// Every call, on every fixture as it is, with three of its bytes changed and
/// cut off in its middle, so that the ways a call has of failing are gone
/// through as well. What the calls hand back is looked at and dropped.
fn make_every_call(dir: &Path) {
    for path in fixtures() {
        let name = path.display().to_string();
        let whole = std::fs::read(&path).unwrap();
        let mut changed = whole.clone();
        for at in [whole.len() / 3, whole.len() / 2, 2 * whole.len() / 3] {
            changed[at] ^= 0x40;
        }
        let cut = whole[..=whole.len() / 2].to_vec();
        for bytes in [whole, changed, cut] {
            let source = Source::memory(name.clone(), bytes);
            let _ = api::info(&source).map(|report| report.json());
            let options = VerifyOptions {
                decode: true,
                census: !is_ac3(&path),
                ..VerifyOptions::default()
            };
            let _ = api::verify(&source, &options).map(|report| (report.clean(), report.json()));
            let _ = api::oamd(&source).map(|report| (report.clean(), report.json()));
            let _ = api::emdf(&source).map(|report| (report.clean(), report.json()));
            let mut sink = PcmBytes::default();
            let _ = api::decode_pcm(
                &source,
                &PcmOptions::default(),
                &mut sink,
                &mut std::io::sink(),
            )
            .and_then(|pcm| pcm.findings())
            .map(|findings| findings.verdict());
            for (adm, interpolation) in [
                (false, Interpolation::Profile),
                (true, Interpolation::Profile),
                (true, Interpolation::Real),
            ] {
                let options = ObjectOptions {
                    adm,
                    interpolation,
                    ..ObjectOptions::default()
                };
                let _ = api::decode_objects(
                    &source,
                    &dir.join("scene"),
                    &options,
                    &mut std::io::sink(),
                )
                .and_then(|written| written.findings())
                .map(|findings| findings.verdict());
            }
        }
    }
}

/// A call prints nothing, whatever it finds. Nothing in a process can read
/// what the process itself wrote, so the test runs itself a second time as a
/// process of its own, makes every call there, and reads what that one
/// wrote: nothing on stderr, and on stdout the lines of the test harness
/// alone.
#[test]
fn the_calls_print_nothing() {
    const AGAIN: &str = "OADEC_API_PRINTS_NOTHING";
    const NAME: &str = "the_calls_print_nothing";
    if std::env::var_os(AGAIN).is_some() {
        let dir = temp("silent");
        make_every_call(&dir);
        std::fs::remove_dir_all(&dir).ok();
        return;
    }
    let out = Command::new(std::env::current_exe().expect("this test"))
        .args(["--exact", NAME, "--nocapture", "--test-threads", "1"])
        .env(AGAIN, "1")
        .output()
        .expect("run this test again");
    assert!(
        out.status.success(),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    assert!(out.stderr.is_empty(), "on stderr: {:?}", text(&out.stderr));
    let stdout = text(&out.stdout);
    // with one thread the harness writes the name of a test before it runs
    // it, so anything the test printed would stand between the name and "ok"
    let ran = format!("test {NAME} ... ok");
    assert!(stdout.lines().any(|line| line == ran), "{stdout:?}");
    let said: Vec<&str> = stdout
        .lines()
        .filter(|line| {
            !(line.is_empty()
                || *line == "running 1 test"
                || *line == ran
                || line.starts_with("test result: ok. 1 passed; 0 failed;"))
        })
        .collect();
    assert!(said.is_empty(), "on stdout: {said:?}");
}

/// A walk over a stream tells whoever watches it how far it has got: what it
/// is doing, how many bytes there are, and the bytes it has read, which never
/// go back and never pass the end. A source nobody watches is walked in
/// silence, which is what every call above was given. The command line
/// watches with the line it draws on a terminal; a call is given its watcher
/// by whoever makes it.
#[test]
fn a_walk_tells_whoever_watches_how_far_it_has_got() {
    use std::sync::{Arc, Mutex};

    type Places = Arc<Mutex<Vec<u64>>>;

    #[derive(Debug, Default)]
    struct Seen {
        walks: Mutex<Vec<(&'static str, u64, Places)>>,
    }

    struct One(Places);

    impl api::Walk for One {
        fn at(&mut self, done: u64) {
            self.0.lock().unwrap().push(done);
        }
    }

    impl api::Watcher for Seen {
        fn begin(&self, what: &'static str, total: u64) -> Box<dyn api::Walk> {
            let places = Places::default();
            self.walks
                .lock()
                .unwrap()
                .push((what, total, Arc::clone(&places)));
            Box::new(One(places))
        }
    }

    for path in fixtures() {
        let size = std::fs::metadata(&path).unwrap().len();
        let seen = Arc::new(Seen::default());
        let watcher: Arc<dyn api::Watcher> = seen.clone();
        let source = Source::file(&path).watched(watcher);
        api::verify(&source, &VerifyOptions::default()).unwrap();
        let walks = seen.walks.lock().unwrap();
        assert!(
            !walks.is_empty(),
            "{}: nobody was told of a walk",
            path.display()
        );
        for (what, total, places) in walks.iter() {
            assert_eq!((*what, *total), ("reading", size), "{}", path.display());
            let places = places.lock().unwrap();
            assert!(
                !places.is_empty(),
                "{}: a walk told nothing",
                path.display()
            );
            assert!(places.is_sorted(), "{}: a walk went back", path.display());
            assert!(*places.last().unwrap() <= size);
        }
    }
}
