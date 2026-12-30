//! What a run came to, as its JSON document and its log say it.
//!
//! A command that is asked for JSON writes one document, whatever its exit
//! code: the report of the run, or, where there is none, what went wrong. A
//! report is held until the run has ended, so that a failure after it does
//! not write a second document. A command refused for the files it names may
//! leave standard output empty instead ([`refused`]). The thread running the
//! command writes it.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Error, Result};
use oadec_engine::integrity::Record;
use serde_json::{Value, json};

use crate::events::Member;
use crate::every::ProgrammeArg;
use crate::{Command, pipe};

thread_local! {
    static RUN: RefCell<Run> = RefCell::new(Run::default());
}

/// The run of a command.
#[derive(Default)]
struct Run {
    /// The input, as the reports of the run name it.
    stream: Option<String>,
    /// JSON is asked for on standard output, or on standard error beside the
    /// samples of `-o -`.
    asked: Option<To>,
    /// The log is asked for on standard output.
    logged: bool,
    /// The run delivers audio or metadata.
    decodes: bool,
    /// Its members are programmes, and not presentations.
    programmes: bool,
    record: Record,
    document: Option<String>,
    /// The command writes its report to [`Out`], and whether it did.
    reports: bool,
    wrote: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Stdout,
    Stderr,
}

fn with<T>(f: impl FnOnce(&mut Run) -> T) -> T {
    RUN.with_borrow_mut(f)
}

/// The run of `command` begins.
pub(crate) fn start(command: &Command) {
    let (stream, json, decodes) = match command {
        Command::Info { file, json, .. }
        | Command::Verify { file, json, .. }
        | Command::Au { file, json, .. }
        | Command::Emdf { file, json, .. }
        | Command::Oamd { file, json, .. }
        | Command::Eac3Fields { file, json }
        | Command::MasterCheck { file, json }
        | Command::Repair { file, json, .. } => (Some(file), *json, false),
        Command::Compare { file, objects, .. } => (Some(file), objects.json, false),
        Command::Rules { json, .. } => (None, *json, false),
        Command::Decode {
            file, json, report, ..
        } => {
            let printed = report
                .as_deref()
                .is_some_and(|path| path.as_os_str() == pipe::STDOUT);
            (Some(file), *json || printed, true)
        }
        _ => (None, false, false),
    };
    let samples = matches!(command, Command::Decode { output, .. }
        if output.as_os_str() == pipe::STDOUT);
    with(|run| {
        *run = Run {
            stream: stream.map(|file| name_of(file)),
            asked: json.then_some(if samples { To::Stderr } else { To::Stdout }),
            logged: matches!(
                command,
                Command::Decode { events: Some(log), .. }
                    | Command::Verify { events: Some(log), .. }
                    if log.as_os_str() == pipe::STDOUT
            ),
            decodes,
            programmes: matches!(
                command,
                Command::Decode {
                    programme: Some(ProgrammeArg::All),
                    ..
                }
            ),
            reports: matches!(
                command,
                Command::Info { .. }
                    | Command::Verify { .. }
                    | Command::Emdf { .. }
                    | Command::Oamd { .. }
            ),
            ..Run::default()
        };
    });
}

fn name_of(file: &Path) -> String {
    if file.as_os_str() == oadec_engine::source::STDIN {
        oadec_engine::source::STDIN_NAME.to_owned()
    } else {
        file.display().to_string()
    }
}

/// The outputs of the run are written to `record`.
pub(crate) fn recorded_in(record: &Record) {
    with(|run| run.record = record.clone());
}

pub(crate) fn record() -> Record {
    with(|run| run.record.clone())
}

/// The files of the command were not found to be apart. Standard output may be
/// redirected to one that it must not write to, or be asked for by the log as
/// well: a file there stays as it is, and the document is left out.
pub(crate) fn refused() {
    let redirected = oadec_engine::output::regular_handle(&io::stdout());
    with(|run| {
        if run.asked == Some(To::Stdout) && (run.logged || !matches!(redirected, Ok(None))) {
            run.asked = None;
        }
    });
}

/// The member `id` of the run, as the log names it.
pub(crate) fn member(id: u8) -> Member {
    if with(|run| run.programmes) {
        Member::programme(id)
    } else {
        Member::presentation(id)
    }
}

/// The document of the run, written once it has ended. Of `--report -` and
/// `--json` together, the one that comes last.
pub(crate) fn document(text: String) {
    with(|run| run.document = Some(text));
}

/// Standard output, for a command that writes its report as it ends.
pub(crate) struct Out;

impl Write for Out {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        with(|run| run.wrote |= !bytes.is_empty());
        io::stdout().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

/// The kind of an error, as the log and the documents name it.
pub(crate) const fn kind(error: &oadec_engine::Error) -> &'static str {
    use oadec_engine::Error;
    match error {
        Error::Io(_) => "io",
        Error::NoStream(_) => "no_stream",
        Error::Refused(_) => "refused",
        Error::Stream(_) => "error",
    }
}

pub(crate) fn chain(error: &Error) -> Vec<String> {
    error.chain().map(ToString::to_string).collect()
}

/// The `delivery` of the run, where it is a decode.
pub(crate) fn delivery() -> Option<Value> {
    with(|run| run.decodes.then(|| run.record.delivery().to_json()))
}

/// The run ended with an error, or before it could report: `kind` and
/// `chain` say why, `exit_code` is what it ends with.
pub(crate) fn failed(kind: &str, chain: &[String], exit_code: u8) {
    let delivery = delivery();
    with(|run| {
        let mut document = json!({
            "stream": run.stream,
            "error": chain.join(": "),
            "error_kind": kind,
            "error_chain": chain,
            "verdict": "failed",
            "exit_code": exit_code,
        });
        if let Some(delivery) = delivery {
            document["delivery"] = delivery;
        }
        run.document = Some(format!("{document}\n"));
    });
}

/// The run has ended well, with `exit_code`: a command that found nothing to
/// report has said so on standard error alone, which is no document.
pub(crate) fn ended(exit_code: u8) {
    if with(|run| run.reports && !run.wrote) {
        let nothing = ["there is nothing to report of the stream".to_owned()];
        failed("no_stream", &nothing, exit_code);
    }
}

/// Writes the document of the run, where JSON is asked for.
pub(crate) fn write() -> Result<()> {
    let (asked, document) = with(|run| (run.asked, run.document.take()));
    let Some(text) = document else {
        return Ok(());
    };
    match asked {
        Some(To::Stdout) => {
            let mut stdout = io::stdout();
            stdout.write_all(text.as_bytes())?;
            stdout.flush()?;
        }
        Some(To::Stderr) => io::stderr().write_all(text.as_bytes())?,
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure after the report was drawn up takes its place: the run has
    /// one document, which says what was delivered before it.
    #[test]
    fn r19_p4_a_failure_after_the_report_leaves_one_document() {
        use oadec_engine::integrity::{Findings, OutputFile, WrittenOutput};
        with(|run| {
            *run = Run {
                stream: Some("s".into()),
                decodes: true,
                ..Run::default()
            }
        });
        let record = Record::default();
        recorded_in(&record);
        let file = OutputFile {
            asked: "o.wav".into(),
            path: "o.wav".into(),
            partial: None,
        };
        let output = WrittenOutput {
            files: vec![file],
            samples: 48_000,
            rate: 48_000,
            cut: None,
        };
        record.written(None, output);
        record.found(None, &Findings::default());
        document("the report\n".into());
        failed("io", &["writing r.json".into(), "full".into()], 2);
        let text = with(|run| run.document.take()).unwrap();
        let said: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(said["error"], "writing r.json: full");
        assert_eq!(said["exit_code"], 2);
        assert_eq!(said["delivery"]["status"], "complete");
        assert_eq!(said["delivery"]["length"]["seconds"], 1.0);
    }
}
