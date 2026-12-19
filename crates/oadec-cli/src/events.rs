//! The command's JSON Lines log. Only the thread running the command writes it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use oadec_diag::{Rule as _, Severity};
use serde_json::{Value, json};

use crate::{Command, pipe};
use oadec_engine::output::OutputGuard;

thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}

/// The warnings of one kind and member: those in the log, and all of them.
#[derive(Default)]
struct Told {
    written: u64,
    total: u64,
}

struct Log {
    writer: Box<dyn Write>,
    sequence: u64,
    error: Option<io::Error>,
    warnings: BTreeMap<(String, Option<Member>), Told>,
    explained_fault: bool,
    explained_loss: bool,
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

const WARNING_LIMIT: u64 = 20;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) struct Member {
    kind: &'static str,
    id: u8,
}

impl Member {
    pub(crate) const fn presentation(id: u8) -> Self {
        Self {
            kind: "presentation",
            id,
        }
    }

    pub(crate) const fn programme(id: u8) -> Self {
        Self {
            kind: "programme",
            id,
        }
    }
}

pub(crate) fn warning(kind: &str, message: &str, member: Option<Member>) {
    warning_at(kind, Severity::Warning, message, member, false, false);
}

pub(crate) fn diagnostic(kind: &str, severity: Severity, message: &str, member: Option<Member>) {
    let fault = severity >= Severity::Error
        && oadec_eac3::RuleId::named(kind).is_none_or(oadec_eac3::RuleId::faults_a_delivery);
    warning_at(kind, severity, message, member, fault, false);
}

pub(crate) fn clipping(count: u64, packed: u64, member: Option<Member>) {
    if count > 0 {
        let severity = if packed > 0 {
            Severity::Error
        } else {
            Severity::Warning
        };
        diagnostic(
            "clipping",
            severity,
            &format!("{count} samples clipped"),
            member,
        );
    }
}

pub(crate) fn finding(finding: &oadec_engine::stream::Finding, member: Option<Member>) {
    if active() {
        let severity = oadec_truehd::RuleId::named(&finding.rule)
            .map(|rule| rule.info().severity)
            .or_else(|| oadec_eac3::RuleId::named(&finding.rule).map(|rule| rule.info().severity))
            .unwrap_or(Severity::Warning);
        diagnostic(&finding.rule, severity, &finding.message, member);
    }
}

/// Counts warnings the decode found and did not list.
pub(crate) fn unlisted(kind: &str, count: u64, member: Option<Member>) {
    with_log(|log| {
        log.warnings
            .entry((kind.to_owned(), member))
            .or_default()
            .total += count;
    });
}

pub(crate) fn warning_at(
    kind: &str,
    severity: Severity,
    message: &str,
    member: Option<Member>,
    faults_delivery: bool,
    declared_loss: bool,
) {
    with_log(|log| {
        let told = log.warnings.entry((kind.to_owned(), member)).or_default();
        told.total += 1;
        if told.written >= WARNING_LIMIT {
            return;
        }
        told.written += 1;
        let mut event = json!({"type": "warning", "kind": kind, "severity": severity.name(),
            "message": message});
        if let Some(member) = member {
            event["member"] = json!(member);
        }
        log.explained_fault |= faults_delivery;
        log.explained_loss |= declared_loss;
        log.write(event);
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

pub(crate) fn member_error(error: &(dyn std::error::Error + 'static), member: Member) {
    with_log(|log| {
        let chain: Vec<String> = std::iter::successors(Some(error), |error| error.source())
            .map(ToString::to_string)
            .collect();
        log.write(
            json!({"type": "error", "kind": "member_failed", "chain": chain, "member": member}),
        );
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
    let redirected_in = if stdin {
        regular_handle(&io::stdin())?
    } else {
        None
    };
    let redirected_out = regular_handle(&io::stdout())?;
    let redirected_err = regular_handle(&io::stderr())?;
    let check_paths = !stdout || redirected_out.is_some();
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
            if check_paths {
                if !stdout
                    && ((*split_mono && render.is_none())
                        || on_layout_change == &Some(crate::args::LayoutChangeArg::Split)
                        || joc_tap.is_some())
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
    if !stdin && check_paths {
        destinations.push(input.clone());
    }
    let writer: Box<dyn Write> = if stdout {
        if let Some(out) = &redirected_out {
            check_open_apart(
                out,
                &destinations,
                redirected_in.iter().chain(&redirected_err),
            )?;
        }
        Box::new(io::stdout())
    } else {
        distinct(path, &destinations)
            .with_context(|| format!("checking --events {}", path.display()))?;
        Box::new(
            open_apart(
                path,
                &destinations,
                redirected_in
                    .iter()
                    .chain(&redirected_out)
                    .chain(&redirected_err),
            )
            .with_context(|| format!("opening --events {}", path.display()))?,
        )
    };
    let mut log = Log {
        writer,
        sequence: 0,
        error: None,
        warnings: BTreeMap::new(),
        explained_fault: false,
        explained_loss: false,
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

fn regular_handle(
    #[cfg(unix)] stream: &impl std::os::fd::AsFd,
    #[cfg(windows)] stream: &impl std::os::windows::io::AsHandle,
    #[cfg(not(any(unix, windows)))] _stream: &impl Sized,
) -> io::Result<Option<File>> {
    #[cfg(unix)]
    let owned = stream.as_fd().try_clone_to_owned();
    #[cfg(windows)]
    let owned = stream.as_handle().try_clone_to_owned();
    #[cfg(any(unix, windows))]
    {
        // A closed standard channel is not a redirected regular file.
        #[cfg(unix)]
        const CLOSED: i32 = 9;
        #[cfg(windows)]
        const CLOSED: i32 = 6;
        let owned = match owned {
            Ok(owned) => owned,
            Err(error) if error.raw_os_error() == Some(CLOSED) => return Ok(None),
            Err(error) => return Err(error),
        };
        let file = File::from(owned);
        Ok(is_regular(&file)?.then_some(file))
    }
    #[cfg(not(any(unix, windows)))]
    Ok(None)
}

fn is_regular(file: &File) -> io::Result<bool> {
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) if special_file(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // Windows supplies synthetic file information for a pipe.
        // It has no timestamps and rejects a file lock as unsupported.
        if metadata.creation_time() == 0 {
            match file.try_lock() {
                Ok(()) => file.unlock()?,
                Err(std::fs::TryLockError::Error(error)) if special_file(&error) => {
                    return Ok(false);
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(metadata.is_file())
}

fn special_file(error: &io::Error) -> bool {
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(1 | 6 | 50 | 109 | 232 | 233)) {
        return true;
    }
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::BrokenPipe
    )
}

fn check_open_apart<'a>(
    file: &File,
    paths: &[PathBuf],
    standard: impl Iterator<Item = &'a File>,
) -> Result<()> {
    // Devices and pipes have no regular-file identity or length to change.
    if !is_regular(file)? {
        return Ok(());
    }
    let guard = OutputGuard::for_open_input(file)?;
    for other in paths {
        guard.check_open_target(other).map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidInput {
                anyhow::anyhow!("the file is also {}", other.display())
            } else {
                error.into()
            }
        })?;
    }
    for other in standard {
        if OutputGuard::same_open_file(file, other)? {
            anyhow::bail!("the file is also a redirected standard stream");
        }
    }
    Ok(())
}

/// Opens a side file and empties it, once the open file is known to be none
/// of `paths` and `standard`. A file made here goes again when refused.
pub(crate) fn open_apart<'a>(
    path: &Path,
    paths: &[PathBuf],
    standard: impl Iterator<Item = &'a File>,
) -> Result<File> {
    let (file, created) = match File::options().write(true).create_new(true).open(path) {
        Ok(file) => (file, true),
        Err(create_error) => (
            File::options()
                .write(true)
                .open(path)
                .map_err(|open_error| {
                    if open_error.kind() == io::ErrorKind::NotFound {
                        create_error
                    } else {
                        open_error
                    }
                })?,
            false,
        ),
    };
    let check = check_open_apart(&file, paths, standard).and_then(|()| {
        if is_regular(&file)? {
            file.set_len(0)?;
        }
        Ok(())
    });
    if let Err(error) = check {
        drop(file);
        if created {
            let rollback = std::fs::remove_file(path);
            #[cfg(windows)]
            let rollback = rollback.or_else(|error| {
                let Some((name, stream)) = path.to_str().and_then(|s| s.rsplit_once("::")) else {
                    return Err(error);
                };
                if !stream.eq_ignore_ascii_case("$DATA") {
                    return Err(error);
                }
                std::fs::remove_file(name)
            });
            rollback.with_context(|| format!("removing the new file after {error:#}"))?;
        }
        return Err(error);
    }
    Ok(file)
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
    // A pipe behind /dev/fd has no path to resolve, and is no file to lose.
    if path.metadata().is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        return Ok(std::path::absolute(path)?);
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
    if (number == 4 && !log.explained_loss) || (number == 7 && !log.explained_fault) {
        let (kind, message) = if number == 4 {
            (
                "declared_loss",
                "The output does not carry the whole programme",
            )
        } else {
            ("integrity", "The stream did not pass the integrity checks")
        };
        let severity = if number == 4 { "warning" } else { "error" };
        log.write(
            json!({"type": "warning", "kind": kind, "severity": severity, "message": message}),
        );
    }
    for ((kind, member), told) in std::mem::take(&mut log.warnings) {
        let omitted = told.total - told.written;
        if omitted > 0 {
            let mut event = json!({"type": "warning", "kind": "warnings_omitted",
                "severity": "info",
                "message": format!("{omitted} further {kind} warnings omitted"),
                "omitted_kind": kind, "omitted": omitted});
            if let Some(member) = member {
                event["member"] = json!(member);
            }
            log.write(event);
        }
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
