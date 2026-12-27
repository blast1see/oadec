//! The CLI report of an existing object or render delivery.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use oadec_engine::damf::{self, Options};
use oadec_engine::integrity::{Findings, OutputFile, Reason, Verdict, WrittenOutput};
use oadec_engine::output::Cut;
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
        let Some(path) = self.path.filter(|p| p.as_os_str() != crate::pipe::STDOUT) else {
            return Ok(());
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
        crate::samples::check_reports(&source.output_guard()?, Some(path), None)
    }

    pub(crate) fn finish(
        self,
        source: &Source,
        data: Option<Value>,
        loss_report: Option<&Path>,
        findings: Findings,
        err: &mut dyn Write,
    ) -> Result<Verdict> {
        self.finish_with(source, data, loss_report, findings, Findings::report, err)
    }

    pub(crate) fn finish_with(
        self,
        source: &Source,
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
        deliver(source, data.as_ref(), &findings)?;
        let verdict = report_findings(&findings, err)?;
        if self.enabled() {
            let mut report = data.expect("a requested report has delivery details");
            report["stream"] = json!(source.name());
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
                    made.extend(loss_report.map(Path::to_path_buf));
                    source
                        .output_guard()?
                        .check_sidecar(path)
                        .map_err(anyhow::Error::from)
                        .and_then(|()| crate::events::open_apart(path, &made, std::iter::empty()))
                        .and_then(|mut file| Ok(file.write_all(text.as_bytes())?))
                        .with_context(|| format!("writing {}", path.display()))?;
                }
            }
            if self.json {
                crate::outcome::document(format!("{report}\n"));
            }
        }
        Ok(verdict)
    }
}

/// Records what `findings` say of the output, and its files where it did not
/// record them as it closed them: those of `data`, a set after another, which
/// hold a part of the programme where the input ends inside a unit.
fn deliver(source: &Source, data: Option<&Value>, findings: &Findings) -> Result<()> {
    let record = source.record();
    let sets = data.and_then(|data| data["object_output"]["sets"].as_array());
    if let Some(sets) = sets.filter(|_| !record.has_output()) {
        let input = source.output_guard()?;
        let cut = input.input_is_cut().then_some(Reason::Cut(Cut::Input));
        for set in sets {
            let parts = set["parts"].as_array().into_iter().flatten();
            let files = parts.filter_map(Value::as_str).map(|part| OutputFile {
                asked: part.into(),
                path: part.into(),
                partial: None,
            });
            record.written(
                None,
                WrittenOutput {
                    files: files.collect(),
                    samples: set["samples"].as_u64().unwrap_or(0),
                    rate: set["rate"]
                        .as_u64()
                        .and_then(|rate| u32::try_from(rate).ok())
                        .unwrap_or(0),
                    cut,
                },
            );
        }
    }
    record.found(None, findings);
    Ok(())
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
    asked.check(source, base, opts)?;
    let written = damf::write(source, base, opts, err)?;
    written.print_summary(err)?;
    written.write_loss_report()?;
    let data = (asked.enabled() || crate::events::active()).then(|| written.output_report());
    asked.finish(
        source,
        data,
        opts.loss_report.as_deref(),
        written.findings()?,
        err,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_rechecks_the_audio_identity_after_delivery() {
        let dir = std::env::temp_dir().join(format!("oadec-late-report-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let audio = dir.join("audio.wav");
        let report = dir.join("report.json");
        std::fs::write(&audio, b"delivered audio").unwrap();
        std::fs::hard_link(&audio, &report).unwrap();
        let asked = Asked {
            json: false,
            path: Some(&report),
        };
        let source = Source::memory("test", &[][..]);
        let result = asked.finish(
            &source,
            Some(json!({"parts": [audio]})),
            None,
            Findings::default(),
            &mut Vec::new(),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(audio).unwrap(), b"delivered audio");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
