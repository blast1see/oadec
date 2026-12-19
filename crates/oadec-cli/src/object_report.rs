//! The CLI report of an existing object or render delivery.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use oadec_engine::damf::{self, Options};
use oadec_engine::integrity::{Findings, Verdict};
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

    pub(crate) fn check(
        self,
        source: &Source,
        base: &Path,
        opts: &Options,
        tap: Option<&Path>,
    ) -> Result<()> {
        let Some(path) = self.path.filter(|p| p.as_os_str() != crate::pipe::STDOUT) else {
            return Ok(());
        };
        if opts.split || tap.is_some() {
            anyhow::bail!(
                "a named --report file cannot be checked against generated output paths with --on-layout-change split or --joc-tap; use --report -"
            );
        }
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
        let verdict = findings.report(err)?;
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
            if let Some(path) = self.path {
                let text = format!("{report:#}\n");
                if path.as_os_str() == crate::pipe::STDOUT {
                    io::stdout().write_all(text.as_bytes())?;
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
                writeln!(io::stdout(), "{report}")?;
            }
        }
        Ok(verdict)
    }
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
    asked.check(source, base, opts, None)?;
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
