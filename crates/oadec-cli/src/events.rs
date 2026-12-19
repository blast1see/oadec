//! The command's JSON Lines log. Only the thread running the command writes it.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::{Command, pipe};
use oadec_engine::output::OutputGuard;

thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}

struct Log {
    writer: Box<dyn Write>,
    sequence: u64,
    error: Option<io::Error>,
    warned: bool,
    walking: bool,
    last_progress: Option<Instant>,
    stdout: bool,
    stdin: bool,
}

impl Log {
    fn write(&mut self, mut event: Value) {
        if self.error.is_some() {
            return;
        }
        self.sequence += 1;
        event["seq"] = json!(self.sequence);
        let mut line = serde_json::to_vec(&event).expect("an event is a JSON value");
        line.push(b'\n');
        self.error = self
            .writer
            .write_all(&line)
            .and_then(|()| self.writer.flush())
            .err();
    }
}

fn with_log<T>(f: impl FnOnce(&mut Log) -> T) -> Option<T> {
    LOG.with_borrow_mut(|log| log.as_mut().map(f))
}

pub(crate) fn active() -> bool {
    with_log(|_| ()).is_some()
}

pub(crate) fn stdout() -> bool {
    with_log(|log| log.stdout).unwrap_or(false)
}

pub(crate) fn warning(kind: &str, message: &str) {
    with_log(|log| {
        log.warned = true;
        log.write(json!({"type": "warning", "kind": kind, "message": message}));
    });
}

pub(crate) fn error(error: anyhow::Error) {
    with_log(|log| {
        use oadec_engine::Error;
        let error = Error::from(error);
        let kind = match &error {
            Error::Io(_) => "io",
            Error::NoStream(_) => "no_stream",
            Error::Refused(_) => "refused",
            Error::Stream(_) => "error",
        };
        let chain: Vec<String> = error.cause().chain().map(ToString::to_string).collect();
        log.write(json!({"type": "error", "kind": kind, "chain": chain}));
    });
}

pub(crate) fn member_error(error: &anyhow::Error) {
    with_log(|log| {
        let chain: Vec<String> = error.chain().map(ToString::to_string).collect();
        log.write(json!({"type": "error", "kind": "member_failed", "chain": chain}));
    });
}

pub(crate) fn start(command: &Command) -> Result<()> {
    let (name, input, events, json_output) = match command {
        Command::Verify {
            file, events, json, ..
        } => ("verify", file, events, *json),
        Command::Decode {
            file, events, json, ..
        } => ("decode", file, events, *json),
        _ => return Ok(()),
    };
    let Some(path) = events else { return Ok(()) };
    let stdout = path.as_os_str() == pipe::STDOUT;
    let stdin = input.as_os_str() == oadec_engine::source::STDIN;
    let mut destinations = Vec::new();
    match command {
        Command::Verify { trace_fifo, .. } => destinations.extend(trace_fifo.iter().cloned()),
        Command::Decode {
            output,
            report,
            format,
            metadata_only,
            pipeline_stats,
            loss_report,
            hrir,
            presentation,
            programme,
            split_mono,
            on_layout_change,
            joc_tap,
            render,
            ..
        } => {
            if stdout
                && (output.as_os_str() == pipe::STDOUT
                    || report
                        .as_deref()
                        .is_some_and(|p| p.as_os_str() == pipe::STDOUT))
            {
                anyhow::bail!(
                    "--events - requires standard output for the event log; -o - or --report - also uses it"
                );
            }
            if !stdout {
                if (*split_mono && render.is_none())
                    || on_layout_change == &Some(crate::args::LayoutChangeArg::Split)
                    || joc_tap.is_some()
                {
                    anyhow::bail!(
                        "a named --events file cannot be checked against generated output paths with --split-mono, --on-layout-change split or --joc-tap; use --events -"
                    );
                }
                if matches!(presentation, Some(crate::args::PresentationArg::All)) {
                    destinations.extend(
                        (0..oadec_truehd::MAX_PRESENTATIONS)
                            .map(|p| oadec_engine::decode::presentation_file(output, p)),
                    );
                } else if matches!(programme, Some(crate::every::ProgrammeArg::All)) {
                    destinations
                        .extend((0..8).map(|p| oadec_engine::decode::programme_file(output, p)));
                } else if let Some(target) = render {
                    destinations.extend(oadec_engine::render::output_paths(
                        output,
                        *target,
                        *split_mono,
                    ));
                } else if matches!(
                    format,
                    crate::args::FormatArg::Damf | crate::args::FormatArg::Adm
                ) {
                    destinations.extend(object_paths(output, *format, *metadata_only)?);
                } else if output.as_os_str() != pipe::STDOUT {
                    destinations.push(output.clone());
                }
                destinations.extend(
                    report
                        .iter()
                        .filter(|p| p.as_os_str() != pipe::STDOUT)
                        .cloned(),
                );
                destinations.extend(pipeline_stats.iter().chain(loss_report).cloned());
                if let Some(path) = hrir {
                    let (wave, metadata) = oadec_engine::hrir::files(path);
                    destinations.extend([wave, metadata]);
                }
            }
        }
        _ => unreachable!(),
    }
    if stdout && json_output {
        anyhow::bail!("--events - and --json both use standard output");
    }
    if !stdin && !stdout {
        destinations.push(input.clone());
    }
    let writer: Box<dyn Write> = if stdout {
        Box::new(io::stdout())
    } else {
        distinct(path, &destinations)
            .with_context(|| format!("checking --events {}", path.display()))?;
        Box::new(
            std::fs::File::create(path)
                .with_context(|| format!("opening --events {}", path.display()))?,
        )
    };
    let mut log = Log {
        writer,
        sequence: 0,
        error: None,
        warned: false,
        walking: false,
        last_progress: None,
        stdout,
        stdin,
    };
    log.write(json!({
        "type": "start", "schema": 1, "version": env!("CARGO_PKG_VERSION"),
        "command": name, "input": input.to_string_lossy(),
    }));
    LOG.with_borrow_mut(|slot| *slot = Some(log));
    Ok(())
}

pub(crate) fn object_paths(
    base: &Path,
    format: crate::args::FormatArg,
    silent: bool,
) -> Result<Vec<PathBuf>> {
    oadec_engine::damf::object_paths(base, format == crate::args::FormatArg::Adm, silent)
}

/// Resolve parent aliases even when the file has yet to be created, and use
/// the engine's file guard for aliases of existing regular files.
pub(crate) fn distinct(path: &Path, others: &[PathBuf]) -> Result<()> {
    let resolved = location(path)?;
    for other in others {
        let other_location = location(other)?;
        let same_location = if cfg!(windows) {
            resolved.to_string_lossy().to_lowercase()
                == other_location.to_string_lossy().to_lowercase()
        } else {
            resolved == other_location
        };
        if same_location {
            anyhow::bail!(
                "{} shares a destination with {}",
                path.display(),
                other.display()
            );
        }
        if other.metadata().is_ok_and(|m| m.is_file()) {
            let guard: OutputGuard = oadec_engine::source::Source::file(other).output_guard()?;
            guard.check(path)?;
        }
    }
    Ok(())
}

fn location(path: &Path) -> io::Result<PathBuf> {
    if let Ok(resolved) = path.canonicalize() {
        return Ok(resolved);
    }
    // A dangling link can become the same destination once the log is made.
    // Refuse it while the link is still safe to leave untouched.
    if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return Err(io::Error::other("unresolved destination symlink"));
    }
    let absolute = std::path::absolute(path)?;
    let Some(name) = absolute.file_name() else {
        return Ok(absolute);
    };
    let parent = absolute.parent().unwrap_or(Path::new("."));
    if parent == absolute {
        return Ok(absolute);
    }
    // Resolve the first existing ancestor for an output directory a writer
    // may create later.
    Ok(location(parent)?.join(name))
}

pub(crate) fn finish(code: ExitCode, err: &mut dyn Write) -> ExitCode {
    let Some(mut log) = LOG.with_borrow_mut(Option::take) else {
        return code;
    };
    let number = [0, 2, 4, 7, pipe::EXIT_RECEIVER_CLOSED]
        .into_iter()
        .find(|&n| ExitCode::from(n) == code)
        .unwrap_or(2);
    if !log.warned && matches!(number, 4 | 7) {
        let (kind, message) = if number == 4 {
            (
                "declared_loss",
                "The output does not carry the whole programme",
            )
        } else {
            ("integrity", "The stream did not pass the integrity checks")
        };
        log.write(json!({"type": "warning", "kind": kind, "message": message}));
    }
    if number == pipe::EXIT_RECEIVER_CLOSED {
        log.write(json!({"type": "error", "kind": "receiver_closed",
            "chain": ["The receiver closed the sample output"]}));
    }
    log.write(json!({"type": "finish", "exit_code": number}));
    if let Some(error) = log.error {
        let _ = writeln!(err, "error: writing --events: {error}");
        return if code == ExitCode::SUCCESS {
            ExitCode::from(2)
        } else {
            code
        };
    }
    code
}

pub(crate) struct Walk {
    name: &'static str,
    total: Option<u64>,
    bytes: u64,
    until_clock_check: u8,
}

impl Walk {
    pub(crate) fn finish(&mut self, bytes: u64) {
        self.bytes = bytes;
    }

    pub(crate) fn begin(name: &'static str, total: u64) -> Option<Self> {
        with_log(|log| {
            if log.walking || log.error.is_some() {
                return None;
            }
            log.walking = true;
            Some(Self {
                name,
                total: (!log.stdin).then_some(total),
                bytes: 0,
                until_clock_check: 0,
            })
        })
        .flatten()
    }

    pub(crate) fn at(&mut self, bytes: u64) {
        self.bytes = bytes;
        if self.until_clock_check > 0 {
            self.until_clock_check -= 1;
            return;
        }
        // The engine reports every access unit or frame. Sample the clock,
        // while retaining the final offset independently of the throttle.
        self.until_clock_check = 31;
        with_log(|log| {
            if log
                .last_progress
                .is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
            {
                self.write(log, false);
            }
        });
    }

    fn write(&self, log: &mut Log, final_update: bool) {
        let mut record = json!({"type": "progress", "walk": self.name, "bytes": self.bytes,
            "final": final_update});
        if let Some(total) = self.total {
            record["total"] = json!(total);
        }
        log.write(record);
        log.last_progress = Some(Instant::now());
    }
}

impl Drop for Walk {
    fn drop(&mut self) {
        with_log(|log| {
            self.write(log, true);
            log.walking = false;
        });
    }
}
