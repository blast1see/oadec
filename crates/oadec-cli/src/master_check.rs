//! `oadec master-check`: what a finished master, a DAMF set or an ADM BWF
//! file, shows of itself (`oadec_spatial::inspect`), as text or as JSON.

use std::io::Write;
use std::path::Path;

use anyhow::{Result, ensure};
use oadec_spatial::inspect::{self, Class, Finding, Format, Report, UNKNOWABLE};
use serde_json::{Value, json};

/// Checks the master `file` and writes the report to `out`. Whether it has no
/// error; warnings do not count.
pub(crate) fn run(file: &Path, json: bool, out: &mut dyn Write) -> Result<bool> {
    // the other files of a set are looked for beside it, and an ADM BWF file
    // is read from both ends
    ensure!(
        file != Path::new("-"),
        "master-check reads the master from a file, not from standard input"
    );
    let report = inspect::check(file)?;
    let clean = report.count(Class::Error) == 0;
    let name = file.display().to_string();
    if json {
        writeln!(out, "{}", document(&name, &report, clean))?;
    } else {
        text(&name, &report, clean, out)?;
    }
    Ok(clean)
}

const fn verdict(clean: bool) -> &'static str {
    if clean { "clean" } else { "non-conformant" }
}

/// The findings, those of errors first.
fn by_class(report: &Report) -> impl Iterator<Item = &Finding> {
    let of = |class| {
        let listed = report.listed().iter();
        listed.filter(move |f| f.rule.class() == class)
    };
    of(Class::Error).chain(of(Class::Warning))
}

fn document(name: &str, report: &Report, clean: bool) -> Value {
    let rules: Vec<_> = report
        .counts()
        .iter()
        .map(|(rule, count)| {
            json!({"rule": rule.id(), "class": rule.class().name(), "count": count})
        })
        .collect();
    let findings: Vec<_> = by_class(report)
        .map(|f| {
            json!({
                "rule": f.rule.id(),
                "class": f.rule.class().name(),
                "part": f.part,
                "line": f.line,
                "element": f.element,
                "sample": f.sample,
                "message": f.message,
            })
        })
        .collect();
    let unknowable: Vec<_> = UNKNOWABLE
        .iter()
        .map(|(id, what)| json!({"id": id, "what": what}))
        .collect();
    json!({
        "file": name,
        "format": match report.format {
            Format::Damf => "damf",
            Format::Adm => "adm",
        },
        "master": {
            "sample_rate": report.sample_rate,
            "channels": report.channels,
            "samples": report.frames,
            "bed": report.bed,
            "objects": report.objects,
            "events": report.events,
            "fps": report.fps,
            "rounded_ends": report.rounded_ends,
        },
        "errors": report.count(Class::Error),
        "warnings": report.count(Class::Warning),
        "rules": rules,
        "findings": findings,
        "unknowable": unknowable,
        "verdict": verdict(clean),
        "exit_code": if clean { 0 } else { crate::EXIT_NONCONFORMANT },
    })
}

fn text(name: &str, report: &Report, clean: bool, out: &mut dyn Write) -> std::io::Result<()> {
    let (kind, events) = match report.format {
        Format::Damf => ("DAMF set", "events"),
        Format::Adm => ("ADM BWF file", "object blocks"),
    };
    writeln!(out, "Master:     {name} ({kind})")?;
    match (report.sample_rate, report.channels, report.frames) {
        (Some(rate), Some(channels), Some(frames)) => writeln!(
            out,
            "Audio:      {channels} columns, {rate} Hz, {frames} samples ({:.3} s)",
            frames as f64 / f64::from(rate.max(1))
        )?,
        _ => writeln!(out, "Audio:      not read")?,
    }
    writeln!(
        out,
        "Programme:  bed {}, {} objects, {} {events}",
        if report.bed.is_empty() {
            "none".to_owned()
        } else {
            // a name of the file: its control characters are not printed
            report.bed.join(" ").escape_debug().to_string()
        },
        report.objects,
        report.events,
    )?;
    if let Some(fps) = &report.fps {
        writeln!(out, "Frame rate: {}", fps.escape_debug())?;
    }
    if report.rounded_ends > 0 {
        writeln!(
            out,
            "Rounding:   {} block ends are within 10 us of the next start (no fault)",
            report.rounded_ends
        )?;
    }
    for finding in by_class(report) {
        write!(
            out,
            "{:<7}     {}: {}",
            finding.rule.class().name(),
            finding.rule.id(),
            finding.part
        )?;
        if let Some(line) = finding.line {
            write!(out, " line {line}")?;
        }
        if let Some(element) = &finding.element {
            write!(out, ", id {}", element.escape_debug())?;
        }
        if let Some(sample) = finding.sample {
            write!(out, ", sample {sample}")?;
        }
        writeln!(out, ": {}", finding.message)?;
    }
    for (rule, count) in report.counts() {
        let listed = report.listed().iter().filter(|f| f.rule == *rule).count() as u64;
        if *count > listed {
            writeln!(
                out,
                "{:<7}     {}: {} more, not listed",
                rule.class().name(),
                rule.id(),
                count - listed
            )?;
        }
    }
    writeln!(
        out,
        "Not seen:   {}",
        UNKNOWABLE.map(|(_, what)| what).join("; ")
    )?;
    writeln!(
        out,
        "Verdict:    {} ({} errors, {} warnings)",
        verdict(clean),
        report.count(Class::Error),
        report.count(Class::Warning)
    )
}
