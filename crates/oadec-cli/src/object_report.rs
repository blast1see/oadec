//! The CLI report of an existing object or render delivery.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use oadec_engine::damf::{self, Options};
use oadec_engine::integrity::{Findings, Verdict};
use oadec_engine::output::OutputGuard;
use oadec_engine::source::Source;
use serde_json::{Value, json};

#[derive(Clone, Copy, Default)]
pub(crate) struct Asked<'a> {
    pub(crate) json: bool,
    pub(crate) path: Option<&'a Path>,
}

impl Asked<'_> {
    pub(crate) fn enabled(self) -> bool {
        self.json || self.path.is_some()
    }

    pub(crate) fn check(self, source: &Source, base: &Path, opts: &Options) -> Result<()> {
        self.guard(source, base, opts).map(drop)
    }

    /// Refuses a report that would be written over a file of the run, and
    /// gives the guard of the source, to be held until the report is written:
    /// an empty one where no file is asked for.
    fn guard(self, source: &Source, base: &Path, opts: &Options) -> Result<OutputGuard> {
        let Some(path) = self.path.filter(|p| p.as_os_str() != crate::pipe::STDOUT) else {
            return Ok(OutputGuard::default());
        };
        let mut outputs = if let Some(to) = &opts.render {
            let target = if to.binaural.is_some() {
                oadec_engine::render::Target::Binaural
            } else {
                oadec_engine::render::Target::Speakers(to.layout)
            };
            oadec_engine::render::output_paths(base, target, to.form.split)
        } else {
            damf::object_paths(base, opts.adm, opts.metadata_only)?
        };
        outputs.extend(opts.loss_report.iter().cloned());
        crate::events::distinct(path, &outputs)?;
        // the writer makes the folder of the output, and the check asks for it
        if let Some(dir) = base.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let input = source
            .output_guard()
            .with_context(|| format!("opening {}", source.name()))?;
        crate::samples::check_reports(&input, Some(path), None)?;
        Ok(input)
    }

    pub(crate) fn finish(
        self,
        source: &Source,
        input: OutputGuard,
        data: Option<Value>,
        loss_report: Option<&Path>,
        findings: Findings,
        err: &mut dyn Write,
    ) -> Result<Verdict> {
        self.finish_with(
            source,
            input,
            data,
            loss_report,
            findings,
            Findings::report,
            err,
        )
    }

    /// Ends the run: says what was found, and writes the report. `input`
    /// guards the source as the run opened it, which may have lost its name
    /// since.
    #[allow(
        clippy::too_many_arguments,
        reason = "the delivery, its source and what is asked of its report"
    )]
    pub(crate) fn finish_with(
        self,
        source: &Source,
        input: OutputGuard,
        data: Option<Value>,
        loss_report: Option<&Path>,
        findings: Findings,
        report_findings: impl FnOnce(&Findings, &mut dyn Write) -> io::Result<Verdict>,
        err: &mut dyn Write,
    ) -> Result<Verdict> {
        if crate::events::active() {
            for message in findings.entries() {
                crate::events::warning_at(
                    "integrity",
                    oadec_diag::Severity::Error,
                    message,
                    None,
                    true,
                    false,
                );
            }
            let level = |field: &str| data.as_ref().map(|report| &report[field]);
            let count = |of: &Value| of["samples"].as_u64().unwrap_or(0);
            crate::events::clipping(level("clipped").map_or(0, count), 0, None);
            if let Some(over) = level("above_full_scale").filter(|of| count(of) > 0) {
                crate::events::warning(
                    "above_full_scale",
                    &format!("{} samples above full scale, kept", count(over)),
                    None,
                );
            }
            if let Some(losses) = data
                .as_ref()
                .and_then(|value| value["object_output"]["losses"].as_object())
            {
                for (kind, count) in losses {
                    use oadec_spatial::{LossClass, LossKind};
                    if let Some(loss) = LossKind::ALL.iter().find(|loss| loss.name() == kind) {
                        let (one, many) = loss.wording();
                        let words = if count.as_u64() == Some(1) { one } else { many };
                        crate::events::warning_at(
                            kind,
                            oadec_diag::Severity::Warning,
                            &format!("{count} {words}."),
                            None,
                            false,
                            loss.class() == LossClass::DeclaredLoss,
                        );
                    }
                }
            }
        }
        let mut verdict = report_findings(&findings, err)?;
        // what is wrong with the file of a track is said where the run ends
        let mut findings = findings;
        if let Some(track) = source.track() {
            track.note(&mut findings);
            if track.is_faulty() {
                verdict = Verdict::Faulty;
            }
        }
        source.record().found(None, &findings);
        if self.enabled() {
            let mut report = data.expect("a requested report has delivery details");
            report["stream"] = json!(source.name());
            if let Some(track) = source.track() {
                report["track"] = track.to_json();
            }
            report["findings"] = json!(findings.entries());
            report["first_problem"] = json!(findings.first());
            report["exit_code"] = json!(verdict.exit_code());
            report["verdict"] = json!(match verdict {
                Verdict::Clean => "clean",
                Verdict::Lossy => "lossy",
                Verdict::Faulty => "faulty",
            });
            report["delivery"] = source.record().delivery().to_json();
            if let Some(path) = self.path {
                let text = format!("{report:#}\n");
                if path.as_os_str() == crate::pipe::STDOUT {
                    crate::outcome::document(text);
                } else {
                    // only now does every output have an identity, which an
                    // alias of one shares whatever its name is
                    let mut made: Vec<PathBuf> = report["parts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part.as_str().map(PathBuf::from))
                        .collect();
                    // of a split output, every set has a loss report
                    let sets = report["object_output"]["sets"].as_array();
                    let sets = sets.map_or(1, Vec::len);
                    made.extend(loss_report.into_iter().flat_map(|first| {
                        (1..=sets).map(move |k| crate::samples::part_name(first, k))
                    }));
                    let complete = report["delivery"]["status"] == "complete";
                    // the report is written over neither of the two, nor kept
                    // beside its name under the name of one
                    let input = input.and(guard_of_the_name(source, path, complete)?);
                    input
                        .check_sidecar(path)
                        .map_err(anyhow::Error::from)
                        .and_then(|()| crate::events::distinct(path, &made))
                        .with_context(|| format!("writing {}", path.display()))?;
                    crate::samples::write_report(&input, path, text.as_bytes())?;
                }
            }
            if self.json {
                crate::outcome::document(format!("{report}\n"));
            }
        }
        Ok(verdict)
    }
}

/// Whether a name that cannot be looked at for `why` has no file: it is gone,
/// or its folder is, or the folder is a file by now, which Unix tells apart.
fn is_gone(why: io::ErrorKind) -> bool {
    matches!(why, io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The guard of the file that has the name of `source` now: it can be another
/// than the one that was read. A name that is gone, with its folder or not,
/// has nothing to guard; one that cannot be looked at fails the report `path`
/// of an output that is `complete` or not.
fn guard_of_the_name(source: &Source, path: &Path, complete: bool) -> Result<OutputGuard> {
    let error = match source.output_guard() {
        Ok(guard) => return Ok(guard),
        Err(e) if is_gone(e.kind()) => return Ok(OutputGuard::default()),
        Err(e) => e,
    };
    let error = anyhow::Error::new(error)
        .context(format!("opening {}", source.name()))
        .context(format!("writing {}", path.display()));
    Err(if complete {
        error.context("the output is complete, but its report is not written")
    } else {
        error
    })
}

/// `error`, which the checks of `source` failed with, with the stream named
/// where none of its causes names it.
fn reading(source: &Source, error: anyhow::Error) -> anyhow::Error {
    let name = source.name();
    let names = [format!("opening {name}"), format!("reading {name}")];
    let named = error.chain().any(|cause| {
        let cause = cause.to_string();
        names.contains(&cause)
    });
    if named {
        return error;
    }
    let [_, reading] = names;
    error.context(reading)
}

pub(crate) fn truehd(
    source: &Source,
    base: &Path,
    opts: &Options,
    asked: Asked<'_>,
    err: &mut dyn Write,
) -> Result<Verdict> {
    if !asked.enabled() && !crate::events::active() {
        return damf::run(source, base, opts, err);
    }
    let input = asked.guard(source, base, opts)?;
    let written = damf::write(source, base, opts, err)?;
    written.print_summary(err)?;
    written.write_loss_report()?;
    let data = (asked.enabled() || crate::events::active()).then(|| written.output_report());
    asked.finish(
        source,
        input,
        data,
        opts.loss_report.as_deref(),
        written.findings().map_err(|e| reading(source, e))?,
        err,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use oadec_engine::eac3_objects::{self, JocCompat};
    use oadec_engine::integrity::{OutputFile, Reason, WrittenOutput};
    use oadec_engine::output::{Cut, OutputGuard};

    use crate::mkv;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "oadec-late-report-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.at(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        /// Every file, by its name.
        fn files(&self) -> Vec<(OsString, Vec<u8>)> {
            let mut files: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap())
                .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    const REPORT: &str = "report.json";

    fn fixture(name: &str) -> Vec<u8> {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::read(fixtures.join(name)).unwrap()
    }

    /// The E-AC-3 stream as the one track of a Matroska file.
    fn film() -> Vec<u8> {
        let stream = fixture("authored-scene.ec3");
        let clusters: Vec<Vec<u8>> = mkv::frames(&stream, false)
            .iter()
            .enumerate()
            .map(|(k, frame)| {
                let block = mkv::simple(1, 0, mkv::Lacing::None, &[frame]);
                mkv::cluster(32 * k as u64, &[block])
            })
            .collect();
        mkv::file(&[mkv::track(1, mkv::AUDIO, "A_EAC3", &[])], &clusters)
    }

    /// The object outputs: a DAMF set, an ADM file and a render.
    fn forms() -> [(&'static str, Options); 3] {
        let layout = oadec_engine::render::layout_named("5.1").unwrap();
        let form = oadec_engine::output::PcmForm::of(oadec_engine::output::Container::Wav);
        let render = Some(oadec_engine::render::RenderTo::speakers(layout, form));
        [
            ("film", Options::default()),
            (
                "film",
                Options {
                    adm: true,
                    ..Options::default()
                },
            ),
            (
                "film.wav",
                Options {
                    render,
                    ..Options::default()
                },
            ),
        ]
    }

    /// A delivery up to its report: what `Asked::finish` is given.
    struct Delivered {
        source: Source,
        input: OutputGuard,
        data: Value,
        losses: Option<PathBuf>,
        findings: Findings,
    }

    impl Delivered {
        fn of(source: Source, base: &Path, opts: &Options, asked: Asked<'_>) -> Self {
            let input = asked.guard(&source, base, opts).unwrap();
            let err = &mut Vec::new();
            let (data, findings) = if oadec_engine::eac3::is_eac3(&source).unwrap() {
                let compat = JocCompat::Standard;
                let done = eac3_objects::write_as(&source, base, opts, compat, false, err).unwrap();
                (done.output_report(), done.findings())
            } else {
                let done = damf::write(&source, base, opts, err).unwrap();
                (done.output_report(), done.findings().unwrap())
            };
            Self {
                source,
                input,
                data,
                losses: None,
                findings,
            }
        }

        /// One of the file `audio`, which nothing decoded.
        fn made(source: Source, audio: &Path) -> Self {
            Self::made_of(source, audio, None)
        }

        /// [`Delivered::made`] of an output that is `cut`.
        fn made_of(source: Source, audio: &Path, cut: Option<Reason>) -> Self {
            let file = OutputFile {
                asked: audio.to_path_buf(),
                path: audio.to_path_buf(),
                partial: None,
            };
            source.record().written(
                None,
                WrittenOutput {
                    files: vec![file],
                    samples: 48_000,
                    rate: 48_000,
                    cut,
                },
            );
            Self {
                input: source.output_guard().unwrap(),
                source,
                data: json!({"parts": [audio]}),
                losses: None,
                findings: Findings::default(),
            }
        }

        fn finish(&self, asked: Asked<'_>) -> Result<Verdict> {
            asked.finish(
                &self.source,
                self.input.clone(),
                Some(self.data.clone()),
                self.losses.as_deref(),
                self.findings.clone(),
                &mut Vec::new(),
            )
        }
    }

    /// The findings of an output that lacks what its form cannot carry.
    fn lossy() -> Findings {
        let mut lost = oadec_spatial::LossLedger::default();
        let kind = oadec_spatial::LossKind::ALL
            .into_iter()
            .find(|kind| kind.class() == oadec_spatial::LossClass::DeclaredLoss);
        lost.note(kind.unwrap(), 0, 0);
        let mut lossy = Findings::default();
        lossy.note_losses(&lost);
        lossy
    }

    fn asked(path: &Path) -> Asked<'_> {
        Asked {
            json: false,
            path: Some(path),
        }
    }

    fn said(result: Result<Verdict>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn a_report_rechecks_the_audio_identity_after_delivery() {
        let dir = Dir::new();
        let audio = dir.file("audio.wav", b"delivered audio");
        let report = dir.at(REPORT);
        std::fs::hard_link(&audio, &report).unwrap();
        let done = Delivered::made(Source::memory("test", &[][..]), &audio);
        assert!(done.finish(asked(&report)).is_err());
        assert_eq!(std::fs::read(audio).unwrap(), b"delivered audio");
    }

    /// A source that loses its name once its sound is delivered takes
    /// nothing from the report, whatever the object output and the stream.
    #[test]
    fn r21_p11_the_report_of_a_source_that_is_gone_is_that_of_one_that_stays() {
        let film = film();
        let streams = [
            ("in.mlp", fixture("authored-scene.mlp")),
            ("in.ec3", fixture("authored-scene.ec3")),
            ("in.mkv", film),
        ];
        for (name, bytes) in &streams {
            for (k, (base, opts)) in forms().iter().enumerate() {
                let dir = Dir::new();
                let input = dir.file(name, bytes);
                let report = dir.at(REPORT);
                let source = Source::named(&input, None).unwrap();
                assert_eq!(source.track().is_some(), *name == "in.mkv");
                let done = Delivered::of(source, &dir.at(base), opts, asked(&report));
                assert_eq!(done.finish(asked(&report)).unwrap(), Verdict::Clean);
                let stays = dir.files();
                assert_eq!(stays.len(), if k == 0 { 5 } else { 3 });
                let took = |files: &[(OsString, Vec<u8>)]| -> Vec<_> {
                    let not_input = |(of, _): &&(OsString, Vec<u8>)| of != name && of != "moved";
                    files.iter().filter(not_input).cloned().collect()
                };
                for gone in ["renamed", "removed"] {
                    if gone == "renamed" {
                        std::fs::rename(&input, dir.at("moved")).unwrap();
                    } else {
                        std::fs::remove_file(dir.at("moved")).unwrap();
                    }
                    std::fs::remove_file(&report).unwrap();
                    let verdict = done.finish(asked(&report)).unwrap();
                    assert_eq!(verdict, Verdict::Clean, "{name} {k} {gone}");
                    assert_eq!(took(&dir.files()), took(&stays), "{name} {k} {gone}");
                }
            }
        }
    }

    /// The exit code of a run whose source is gone is that of its verdict,
    /// and an earlier report makes room for the new one.
    #[test]
    fn r21_p11_a_source_that_is_gone_leaves_the_verdict() {
        let lossy = lossy();
        let mut faulty = Findings::default();
        faulty.note(1, "frames concealed");
        for (findings, code) in [(Findings::default(), 0), (lossy, 4), (faulty, 7)] {
            let dir = Dir::new();
            let input = dir.file("in.ec3", b"the stream");
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.file(REPORT, b"an earlier report");
            let mut done = Delivered::made(Source::file(&input), &audio);
            done.findings = findings;
            std::fs::remove_file(&input).unwrap();
            let verdict = done.finish(asked(&report)).unwrap();
            assert_eq!(verdict.exit_code(), code);
            let written: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
            assert_eq!(written["exit_code"], code);
            assert_eq!(dir.files().len(), 2);
        }
    }

    /// A damaged stream, read to its end, keeps exit code 7.
    #[test]
    fn r21_p11_a_damaged_stream_that_is_gone_is_reported_as_damaged() {
        for name in ["authored-scene.mlp", "authored-scene.ec3"] {
            let dir = Dir::new();
            let mut bytes = fixture(name);
            let middle = bytes.len() / 2;
            for byte in &mut bytes[middle..middle + 40] {
                *byte ^= 0x5a;
            }
            let input = dir.file("in", &bytes);
            let report = dir.at(REPORT);
            let opts = &forms()[1].1;
            let done = Delivered::of(Source::file(&input), &dir.at("film"), opts, asked(&report));
            assert_eq!(done.finish(asked(&report)).unwrap(), Verdict::Faulty);
            let stays = std::fs::read(&report).unwrap();
            std::fs::remove_file(&report).unwrap();
            std::fs::remove_file(&input).unwrap();
            assert_eq!(done.finish(asked(&report)).unwrap().exit_code(), 7);
            assert_eq!(std::fs::read(&report).unwrap(), stays, "{name}");
        }
    }

    /// Windows gives a file the creation time of the one that had its name a
    /// moment before, and one time to files made in one moment, by which they
    /// are told apart: `path` gets one of its own, of `hours` ago.
    #[cfg(windows)]
    fn another(path: &Path, hours: u64) {
        use std::os::windows::fs::FileTimesExt as _;
        let ago = std::time::Duration::from_secs(3600 * hours);
        let created = std::time::SystemTime::now() - ago;
        let times = std::fs::FileTimes::new().set_created(created);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(times).unwrap();
    }

    #[cfg(not(windows))]
    fn another(_: &Path, _: u64) {}

    /// The report is written over none of these, under whatever name: the
    /// stream that was read, a file that has its name since, the sound.
    #[test]
    fn r21_p11_a_late_report_keeps_the_sources_and_the_sound() {
        // what the name of the report leads to, and whether another file has
        // the name of the source by then
        for (alias, replaced) in [
            ("moved", false),
            ("moved", true),
            ("in.ec3", true),
            ("audio.wav", false),
            ("audio.wav", true),
        ] {
            let dir = Dir::new();
            let input = dir.file("in.ec3", b"the stream");
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.at(REPORT);
            let done = Delivered::made(Source::file(&input), &audio);
            std::fs::rename(&input, dir.at("moved")).unwrap();
            if replaced {
                another(&dir.file("in.ec3", b"another stream"), 1);
            }
            std::fs::hard_link(dir.at(alias), &report).unwrap();
            let before = dir.files();
            let said = said(done.finish(asked(&report)));
            assert!(said.starts_with(&format!("writing {}: ", report.display())));
            let why = if alias == "audio.wav" {
                "shares a destination with"
            } else {
                "is the input file"
            };
            assert!(said.contains(why), "{alias} {replaced}: {said}");
            // the link still leads to the file it led to
            std::fs::write(dir.at(alias), b"seen under both names").unwrap();
            assert_eq!(std::fs::read(&report).unwrap(), b"seen under both names");
            std::fs::write(
                dir.at(alias),
                &before.iter().find(|f| f.0 == alias).unwrap().1,
            )
            .unwrap();
            assert_eq!(dir.files(), before, "{alias} {replaced}");

            // under a name of its own the report is written beside them all
            std::fs::remove_file(&report).unwrap();
            let before = dir.files();
            assert_eq!(done.finish(asked(&report)).unwrap(), Verdict::Clean);
            std::fs::remove_file(&report).unwrap();
            assert_eq!(dir.files(), before, "{alias} {replaced}");
        }
    }

    /// Round 22: a report that is named as a data stream of the file that was
    /// read, by whatever name it has by then, or of the sound is not written
    /// on Windows. Elsewhere the name is that of a file.
    #[test]
    fn r22_p1_a_late_report_is_no_data_stream_of_the_source_or_the_sound() {
        for file in ["moved", "linked", "in.ec3", "audio.wav", "sound"] {
            for there in [false, true] {
                let dir = Dir::new();
                let input = dir.file("in.ec3", b"the stream");
                let audio = dir.file("audio.wav", b"delivered audio");
                let report = dir.at(&format!("{file}:ads"));
                let done = Delivered::made(Source::file(&input), &audio);
                std::fs::rename(&input, dir.at("moved")).unwrap();
                another(&dir.file("in.ec3", b"another stream"), 1);
                another(&audio, 2);
                std::fs::hard_link(dir.at("moved"), dir.at("linked")).unwrap();
                std::fs::hard_link(&audio, dir.at("sound")).unwrap();
                if there {
                    std::fs::write(&report, b"an earlier stream").unwrap();
                }
                let before = dir.files();
                let result = done.finish(asked(&report));
                if cfg!(windows) {
                    let said = said(result);
                    assert!(said.starts_with(&format!("writing {}: ", report.display())));
                    let why = if matches!(file, "audio.wav" | "sound") {
                        "shares a destination with"
                    } else {
                        "is the input file"
                    };
                    assert!(said.contains(why), "{file} {there}: {said}");
                    let stream = std::fs::read(&report).ok();
                    assert_eq!(stream, there.then(|| b"an earlier stream".to_vec()));
                    assert_eq!(dir.files(), before, "{file} {there}");
                } else {
                    assert_eq!(result.unwrap(), Verdict::Clean, "{file} {there}");
                    let written = std::fs::read(&report).unwrap();
                    let written: Value = serde_json::from_slice(&written).unwrap();
                    assert_eq!(written["exit_code"], 0);
                }
            }
        }
    }

    /// Round 22: where a data stream was read, its file is kept as well,
    /// whatever its name is by then.
    #[cfg(windows)]
    #[test]
    fn r22_p1_a_late_report_keeps_the_file_of_the_stream_that_was_read() {
        for name in ["moved", "moved:other"] {
            let dir = Dir::new();
            dir.file("carrier", b"the file");
            let input = dir.file("carrier:in", b"the stream");
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.at(name);
            let done = Delivered::made(Source::file(&input), &audio);
            std::fs::rename(dir.at("carrier"), dir.at("moved")).unwrap();
            let said = said(done.finish(asked(&report)));
            assert!(said.contains("is the input file"), "{name}: {said}");
            assert_eq!(std::fs::read(dir.at("moved:in")).unwrap(), b"the stream");
            assert_eq!(std::fs::read(dir.at("moved")).unwrap(), b"the file");
            assert!(!dir.at("moved:other").exists());
        }
    }

    /// A report whose name another program holds is kept beside it, under no
    /// name of a source: neither of the stream that was read, wherever it is
    /// by then, nor of a file that has its name since. The names of partial
    /// output are the only ones an input may have.
    #[test]
    #[cfg(windows)]
    fn r21_p11_a_report_beside_its_name_keeps_the_sources() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const BESIDE: [&str; 2] = ["report.partial.json", "report.partial-2.json"];
        for (was, moved) in [(0, 1), (1, 0)] {
            let dir = Dir::new();
            let input = dir.file(BESIDE[was], b"the stream");
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.file(REPORT, b"an earlier report");
            let done = Delivered::made(Source::file(&input), &audio);
            std::fs::rename(&input, dir.at(BESIDE[moved])).unwrap();
            another(&dir.file(BESIDE[was], b"another stream"), 1);
            another(&report, 2);
            let mut before = dir.files();
            let mut options = std::fs::File::options();
            let held = options.read(true).share_mode(0x1 | 0x2).open(&report);
            let said = said(done.finish(asked(&report)));
            drop(held.unwrap());
            assert!(said.contains("report.partial-3.json"), "{said}");
            let third = dir.at("report.partial-3.json");
            let written: Value = serde_json::from_slice(&std::fs::read(&third).unwrap()).unwrap();
            assert_eq!(written["exit_code"], 0);
            std::fs::remove_file(third).unwrap();
            before.sort();
            assert_eq!(dir.files(), before, "{}", BESIDE[was]);
        }
    }

    /// A folder that is a file by then has no source in it any more.
    #[test]
    fn r21_p11_a_source_whose_folder_is_a_file_is_gone() {
        let dir = Dir::new();
        let folder = dir.at("folder");
        std::fs::create_dir(&folder).unwrap();
        let input = dir.file("folder/in.ec3", b"the stream");
        let audio = dir.file("audio.wav", b"delivered audio");
        let report = dir.at(REPORT);
        let done = Delivered::made(Source::file(&input), &audio);
        std::fs::remove_file(&input).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::fs::write(&folder, b"a file").unwrap();
        assert_eq!(done.finish(asked(&report)).unwrap(), Verdict::Clean);
        assert!(report.exists());
        // as Unix says it, on every system
        assert!(is_gone(io::ErrorKind::NotADirectory));
        assert!(!is_gone(io::ErrorKind::PermissionDenied));
    }

    /// The loss report of every set of a split output is a file of the run.
    #[test]
    fn r21_p11_a_late_report_keeps_the_loss_report_of_every_set() {
        let two = json!({"sets": [{}, {}]});
        for (name, output) in [
            ("loss.json", json!({})),
            ("loss.json", two.clone()),
            ("loss.002.json", two),
        ] {
            let dir = Dir::new();
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.at(REPORT);
            let mut done = Delivered::made(Source::memory("test", &[][..]), &audio);
            done.data["object_output"] = output;
            done.losses = Some(dir.at("loss.json"));
            dir.file("loss.json", b"losses of the first set");
            dir.file("loss.002.json", b"losses of the second set");
            std::fs::hard_link(dir.at(name), &report).unwrap();
            let before = dir.files();
            let said = said(done.finish(asked(&report)));
            assert!(said.contains("shares a destination with"), "{name}: {said}");
            assert_eq!(dir.files(), before, "{name}");
        }
    }

    /// A report that has no folder to be written to is refused before the
    /// stream is decoded.
    #[test]
    fn r21_p11_a_report_that_cannot_be_written_stops_the_run_before_the_sound() {
        let dir = Dir::new();
        let source = Source::memory("in.mlp", fixture("authored-scene.mlp"));
        let report = dir.at("absent").join(REPORT);
        for (base, opts) in &forms() {
            let base = &dir.at(base);
            let said = said(truehd(&source, base, opts, asked(&report), &mut Vec::new()));
            assert!(said.starts_with(&format!("writing {}: ", report.display())));
            assert!(dir.files().is_empty());
        }
    }

    /// Makes `path`, which has no file, a name that cannot be opened and is
    /// not a missing one, for as long as what comes back is held.
    #[cfg(windows)]
    fn closed(path: &Path) -> impl Sized {
        use std::os::windows::fs::OpenOptionsExt as _;
        let mut options = std::fs::File::options();
        options.write(true).create_new(true).share_mode(0);
        options.open(path).unwrap()
    }

    #[cfg(unix)]
    fn closed(path: &Path) -> impl Sized {
        std::os::unix::fs::symlink(path, path).unwrap();
    }

    /// A name that cannot be looked at is not taken for a missing one. The
    /// error names the source and the report, and says that the output is
    /// complete where its record does.
    #[test]
    #[cfg(any(unix, windows))]
    fn r21_p11_a_source_that_cannot_be_looked_at_is_no_missing_one() {
        let mut faulty = Findings::default();
        faulty.note(1, "frames concealed");
        let cut = Some(Reason::Cut(Cut::Input));
        // by the record of the delivery, not by the verdict
        for (findings, cut, complete) in [
            (Findings::default(), None, true),
            (lossy(), None, true),
            (faulty, None, false),
            (Findings::default(), cut, false),
        ] {
            let dir = Dir::new();
            let input = dir.file("in.ec3", b"the stream");
            let audio = dir.file("audio.wav", b"delivered audio");
            let report = dir.file(REPORT, b"an earlier report");
            let mut done = Delivered::made_of(Source::file(&input), &audio, cut);
            done.findings = findings;
            std::fs::rename(&input, dir.at("moved")).unwrap();
            let _held = closed(&input);
            let error = done.finish(asked(&report)).unwrap_err();
            let mut chain: Vec<String> = error.chain().map(ToString::to_string).collect();
            assert!(!chain.pop().unwrap().contains("in.ec3"));
            let mut named = vec![
                format!("writing {}", report.display()),
                format!("opening {}", input.display()),
            ];
            if complete {
                named.insert(
                    0,
                    "the output is complete, but its report is not written".into(),
                );
            }
            assert_eq!(chain, named);
            assert_eq!(std::fs::read(&report).unwrap(), b"an earlier report");
            assert_eq!(std::fs::read(&audio).unwrap(), b"delivered audio");
        }
    }

    /// A source that is not there before the run is named, once.
    #[test]
    fn r21_p11_a_source_that_is_not_there_is_named_before_the_run() {
        let dir = Dir::new();
        let source = Source::file(&dir.at("in.ec3"));
        let report = dir.at(REPORT);
        for (base, opts) in &forms() {
            let error = asked(&report)
                .check(&source, &dir.at(base), opts)
                .unwrap_err();
            let chain: Vec<String> = error.chain().map(ToString::to_string).collect();
            assert_eq!(chain.len(), 2, "{chain:?}");
            assert_eq!(chain[0], format!("opening {}", source.name()));
        }
        assert!(dir.files().is_empty());
    }

    /// What the checks of the stream failed with names the stream, once.
    #[test]
    fn r21_p11_an_error_of_the_checks_names_the_stream_once() {
        let source = Source::memory("in.thd", &[][..]);
        let system = || anyhow::Error::new(io::Error::other("a bad sector"));
        let said = |error| format!("{:#}", reading(&source, error));
        assert_eq!(said(system()), "reading in.thd: a bad sector");
        for named in ["opening in.thd", "reading in.thd"] {
            assert_eq!(
                said(system().context(named)),
                format!("{named}: a bad sector")
            );
        }
        for other in ["opening other.thd", "opening in.thd.bak"] {
            assert_eq!(
                said(system().context(other)),
                format!("reading in.thd: {other}: a bad sector")
            );
        }
    }

    /// Standard error of a run, on which something happens once the output
    /// has its name: the summary is the first that is said after that.
    struct Once<F: FnMut()> {
        delivered: PathBuf,
        then: Option<F>,
    }

    impl<F: FnMut()> Write for Once<F> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.delivered.exists()
                && let Some(mut then) = self.then.take()
            {
                then();
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The commands hold what they opened until the report is written. The
    /// TrueHD run is one of metadata alone, which no second pass over the
    /// source accompanies: nothing reads it by the time it is moved.
    #[test]
    fn r21_p11_a_run_holds_its_source_until_the_report_is_written() {
        for name in ["authored-scene.mlp", "authored-scene.ec3"] {
            for linked in [false, true] {
                let dir = Dir::new();
                let bytes = fixture(name);
                let input = dir.file("in", &bytes);
                let moved = dir.at("moved");
                let report = dir.at(REPORT);
                let base = dir.at("film");
                let mut err = Once {
                    delivered: dir.at("film.atmos"),
                    then: Some(|| {
                        std::fs::rename(&input, &moved).unwrap();
                        if linked {
                            std::fs::hard_link(&moved, &report).unwrap();
                        }
                    }),
                };
                let source = Source::file(&input);
                let opts = Options {
                    metadata_only: true,
                    ..Options::default()
                };
                let result = if name.ends_with("mlp") {
                    truehd(&source, &base, &opts, asked(&report), &mut err)
                } else {
                    let compat = JocCompat::Standard;
                    let asked = asked(&report);
                    crate::run_eac3_objects(
                        &source, &base, &opts, compat, false, None, asked, &mut err,
                    )
                };
                assert!(err.then.is_none());
                assert_eq!(std::fs::read(&moved).unwrap(), bytes);
                if linked {
                    assert!(said(result).contains("is the input file"));
                } else {
                    assert_eq!(result.unwrap(), Verdict::Clean);
                    let report: Value =
                        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
                    assert_eq!(report["delivery"]["status"], "complete");
                }
            }
        }
    }
}
