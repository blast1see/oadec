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
use oadec_engine::output::{OutputGuard, is_regular, regular_handle};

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

pub(crate) fn error(kind: &str, chain: &[String]) {
    with_log(|log| log.write(json!({"type": "error", "kind": kind, "chain": chain})));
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

pub(crate) fn start(command: &Command, destinations: &[PathBuf]) -> Result<()> {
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
    if let Command::Decode { output, report, .. } = command
        && stdout
        && (output.as_os_str() == pipe::STDOUT
            || report
                .as_deref()
                .is_some_and(|p| p.as_os_str() == pipe::STDOUT))
    {
        anyhow::bail!(
            "--events - requires standard output for the event log; -o - or --report - also uses it"
        );
    }
    if stdout && json_output {
        anyhow::bail!("--events - and --json both use standard output");
    }
    let writer: Box<dyn Write> = if stdout {
        if let Some(out) = &redirected_out {
            check_open_apart(
                out,
                destinations,
                redirected_in.iter().chain(&redirected_err),
            )?;
        }
        Box::new(io::stdout())
    } else {
        Box::new(
            open_apart(
                path,
                destinations,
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

#[cfg(all(test, any(unix, windows)))]
#[test]
fn a_late_open_checks_a_redirected_file_even_without_its_path() {
    let dir = std::env::temp_dir().join(format!("oadec-late-events-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let original = dir.join("redirected");
    let alias = dir.join("events.jsonl");
    std::fs::write(&original, b"already written").unwrap();
    std::fs::hard_link(&original, &alias).unwrap();
    let modified = original.metadata().unwrap().modified().unwrap();
    let redirected = File::open(&original).unwrap();

    let error = open_apart(&alias, &[], std::iter::once(&redirected)).unwrap_err();
    assert!(error.to_string().contains("redirected standard stream"));
    assert_eq!(std::fs::read(&original).unwrap(), b"already written");
    assert_eq!(original.metadata().unwrap().modified().unwrap(), modified);

    drop(redirected);
    std::fs::remove_file(alias).unwrap();
    std::fs::remove_file(original).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

pub(crate) fn object_paths(
    base: &Path,
    format: crate::args::FormatArg,
    silent: bool,
) -> Result<Vec<PathBuf>> {
    oadec_engine::damf::object_paths(base, format == crate::args::FormatArg::Adm, silent)
}

pub(crate) fn distinct(path: &Path, others: &[PathBuf]) -> Result<()> {
    for other in others {
        OutputGuard::check_distinct(path, other)?;
    }
    Ok(())
}

/// Tells what the stream lacks, of every member that has a delivery.
fn missing() {
    for (id, parts, count) in crate::outcome::record().missing() {
        let member = id.map(crate::outcome::member);
        unlisted("missing_samples", count, member);
        with_log(|log| {
            let told = log
                .warnings
                .entry(("missing_samples".to_owned(), member))
                .or_default();
            let listed = parts.len().min(WARNING_LIMIT as usize);
            told.written += listed as u64;
            for part in &parts[..listed] {
                let mut event = json!({"type": "warning", "kind": "missing_samples",
                    "severity": "warning", "message": part.words(), "missing": part.to_json()});
                if let Some(member) = member {
                    event["member"] = json!(member);
                }
                log.write(event);
            }
        });
    }
}

/// Tells the places at which access units are missing, of every member that
/// has a delivery.
fn suspect() {
    const KIND: &str = "suspect_samples";
    for (id, places) in crate::outcome::record().suspect() {
        let member = id.map(crate::outcome::member);
        let kept = places.kept();
        let listed = kept.len().min(WARNING_LIMIT as usize);
        with_log(|log| {
            let told = log.warnings.entry((KIND.to_owned(), member)).or_default();
            told.total += places.count();
            told.written += listed as u64;
            for place in &kept[..listed] {
                let mut event = json!({"type": "warning", "kind": KIND, "severity": "warning",
                    "message": place.to_string(), "suspect": place.to_json()});
                if let Some(member) = member {
                    event["member"] = json!(member);
                }
                log.write(event);
            }
        });
    }
}

/// Tells what the decode found wrong, where nothing in the log says yet why
/// the run ends with `code`.
fn faults(code: ExitCode) {
    if number_of(code) != 7 || with_log(|log| log.explained_fault) != Some(false) {
        return;
    }
    for (id, found) in crate::outcome::record().wrong() {
        let member = id.map(crate::outcome::member);
        for message in found {
            warning_at("integrity", Severity::Error, &message, member, true, false);
        }
    }
}

/// The number of an exit code, one of those oadec has.
pub(crate) fn number_of(code: ExitCode) -> u8 {
    [0, 2, 4, 7, pipe::EXIT_RECEIVER_CLOSED]
        .into_iter()
        .find(|&n| ExitCode::from(n) == code)
        .unwrap_or(2)
}

pub(crate) fn finish(code: ExitCode, err: &mut dyn Write) -> ExitCode {
    suspect();
    missing();
    faults(code);
    let Some(mut log) = LOG.with_borrow_mut(Option::take) else {
        return code;
    };
    let number = number_of(code);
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
            "chain": [pipe::RECEIVER_CLOSED]}));
    }
    let mut finish = json!({"type": "finish", "exit_code": number});
    if let Some(delivery) = crate::outcome::delivery() {
        finish["delivery"] = delivery;
    }
    log.write(finish);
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

#[cfg(test)]
#[path = "../tests/support/schema.rs"]
mod schema;

/// What the stream lacks is in the log of each member, the first parts one by
/// one and the others by their number.
#[cfg(test)]
#[test]
fn r19_p4_missing_parts_are_in_the_log() {
    use oadec_engine::integrity::{Findings, Missing, MissingBasis, Record};
    use std::rc::Rc;

    struct Kept(Rc<RefCell<Vec<u8>>>);
    impl Write for Kept {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let lacks = |count: u64| {
        let mut findings = Findings::default();
        for k in 0..count {
            findings.miss(Missing {
                byte_offset: 1_000 * k,
                sample: (k > 0).then_some(1_536 * k),
                samples: (k > 0).then_some(1_536),
                filled: k % 2 == 1,
                unfilled: None,
                basis: MissingBasis::JocSequence,
            });
        }
        findings
    };
    let record = Record::default();
    record.found(Some(0), &lacks(2));
    record.found(Some(1), &lacks(300));
    record.found(Some(2), &lacks(0));
    crate::outcome::recorded_in(&record);
    let written = Rc::new(RefCell::new(Vec::new()));
    LOG.with_borrow_mut(|log| {
        *log = Some(Log {
            writer: Box::new(Kept(written.clone())),
            sequence: 0,
            error: None,
            warnings: BTreeMap::new(),
            explained_fault: false,
            explained_loss: false,
            walking: false,
            last_progress: None,
            stdout: false,
            stdin: false,
        });
    });
    assert_eq!(
        finish(ExitCode::SUCCESS, &mut io::sink()),
        ExitCode::SUCCESS
    );

    let root = include_str!("../../../docs/schemas/events.schema.json");
    let root: Value = serde_json::from_str(root).unwrap();
    let text = String::from_utf8(written.borrow().clone()).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for row in &rows {
        let mut errors = Vec::new();
        schema::validate(&root, &root, row, "$", &mut errors);
        assert!(errors.is_empty(), "{errors:?}: {row}");
    }
    let of = |id: u8| {
        let mine = rows
            .iter()
            .filter(|row| row["kind"] == "missing_samples" && row["member"]["id"] == id);
        mine.collect::<Vec<_>>()
    };
    assert_eq!((of(0).len(), of(1).len(), of(2).len()), (2, 20, 0));
    assert!(of(0)[0]["missing"]["samples"].is_null());
    assert_eq!(of(0)[1]["missing"]["samples"], 1_536);
    assert_eq!(of(0)[1]["missing"]["filled"], true);
    let omitted: Vec<&Value> = rows
        .iter()
        .filter(|row| row["kind"] == "warnings_omitted")
        .collect();
    assert_eq!(omitted.len(), 1, "{text}");
    assert_eq!(omitted[0]["omitted_kind"], "missing_samples");
    assert_eq!(omitted[0]["omitted"], 280);
    assert_eq!(omitted[0]["member"]["id"], 1);
}
