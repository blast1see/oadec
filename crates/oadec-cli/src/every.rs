//! `decode --programme all`, and `decode -p all` with a report: every
//! member of a stream in one pass, each to a file of its own.
//!
//! A member is a programme of an AC-3 family stream or a presentation of a
//! TrueHD stream. The stream is read once ([`decode_reader_every`]) and each
//! member is written to the file its decode alone would write, byte for
//! byte, named by [`programme_file`] or [`presentation_file`]. What the run
//! says of each is what the decode of it alone says, member by member, and
//! the run ends with the exit code of [`combined_exit_code`].
//!
//! `decode -p all` without `--json` or `--report` is not here: it is
//! `oadec_engine::decode::run_every`, as it always was.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use oadec_engine::api::{PcmFile, PcmOptions, PcmSink};
use oadec_engine::decode::{presentation_file, programme_file};
use oadec_engine::integrity::Record;
use oadec_engine::output::{Clipping, Cut, PcmForm};
use oadec_engine::source::{STDIN, STDIN_NAME, piped_stdin};
use oadec_engine::stream::{
    Every, EverySink, LayoutChange, MemberEnd, PcmFrame, StreamEvent, StreamOptions,
    decode_reader_every,
};
use serde_json::{Value, json};

use crate::progress::Terminal;

/// `--programme` of `decode`: one programme, by the substream id of its
/// independent substream, or every one the stream carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProgrammeArg {
    One(u8),
    All,
}

impl std::str::FromStr for ProgrammeArg {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "all" {
            return Ok(Self::All);
        }
        match s.parse::<u8>() {
            Ok(n) if n <= 7 => Ok(Self::One(n)),
            _ => Err(format!("a programme is a number, 0 to 7, or all: not {s}")),
        }
    }
}

/// The refusal of what makes no files of samples.
pub(crate) const PROGRAMMES_ARE_SAMPLES: &str = "--programme all writes every programme of an \
     AC-3 or E-AC-3 stream as samples, a file each; an object output is of programme 0: ask for \
     --format pcm, wav, caf or w64";

/// The refusal of what writes one stream, or begins or ends a decode of one.
pub(crate) const PROGRAMMES_ARE_FILES: &str = "--programme all writes every programme to a file \
     of its own (OUT.g0.wav, OUT.g1.wav, ...): name a file, and leave out -o -, --start and \
     --on-layout-change, which are of the decode of one programme";

/// The refusal of the options of the decode of a TrueHD stream.
pub(crate) const PROGRAMMES_TAKE_LITTLE: &str = "--programme all decodes an AC-3 or E-AC-3 \
     stream to samples: it takes --format, --order, --drop-decoder-delay, --core-only, \
     --no-dither, --no-tpnp, --ecpl-spec, --decorrelate, --json and --report, and none of the options of an object \
     output or of a TrueHD decode";

/// The refusal of every programme and every presentation at once.
pub(crate) const PROGRAMMES_OR_PRESENTATIONS: &str = "--programme all and -p are of two kinds \
     of stream: an AC-3 or E-AC-3 stream has programmes, a TrueHD stream presentations; ask for \
     one";

/// The exit code of a run that decoded every member: the one whose meaning
/// weighs most, and not the largest number. 2, a decode that could not go
/// on, before 7, an output that is not trustworthy, before 4, an output with
/// a declared loss, before 0. 141 is never among them: no member is written
/// to standard output.
pub(crate) fn combined_exit_code(codes: impl IntoIterator<Item = u8>) -> u8 {
    let codes: Vec<u8> = codes.into_iter().collect();
    [2, 7, 4]
        .into_iter()
        .find(|worst| codes.contains(worst))
        .unwrap_or(0)
}

/// What a decode of every member is asked.
#[derive(Debug)]
pub(crate) struct Asked {
    /// The stream: a path, or `-` for standard input.
    pub file: PathBuf,
    /// The output the members' files are named after.
    pub output: PathBuf,
    /// The container, the samples and the files written of each member.
    pub form: PcmForm,
    /// How the samples of every member are decoded; neither a programme
    /// nor a presentation is named.
    pub pcm: PcmOptions,
    /// The fill `--aht-coupling-fill` names, where it is given: what the
    /// decode takes is in `pcm`, and only a fill that is named is said.
    pub fill_given: Option<oadec_eac3::frame::AhtCouplingFill>,
    /// What `--threads` names, where it is given and changes nothing: it is
    /// said once the stream is known to be one of the AC-3 family.
    pub threads_given: Option<usize>,
    /// Programmes or presentations.
    pub every: Every,
    /// The report as JSON on standard output, instead of the summaries in
    /// text.
    pub json: bool,
    /// Where the JSON report is written as well; `-` is standard output.
    pub report: Option<PathBuf>,
    /// Where the use of the queue, and the reading of the stream, is
    /// written.
    pub pipeline_stats: Option<PathBuf>,
}

/// The file member `id` is written to.
fn file_of(asked: &Asked, id: u8) -> PathBuf {
    match asked.every {
        Every::Programmes => programme_file(&asked.output, id),
        Every::Presentations => presentation_file(&asked.output, usize::from(id)),
    }
}

/// What a member is called.
fn noun(every: Every) -> &'static str {
    match every {
        Every::Programmes => "programme",
        Every::Presentations => "presentation",
    }
}

fn event_member(every: Every, id: u8) -> crate::events::Member {
    match every {
        Every::Programmes => crate::events::Member::programme(id),
        Every::Presentations => crate::events::Member::presentation(id),
    }
}

/// One member as the run writes it.
struct Member {
    out: PcmFile,
    /// What the report lists: everything but the remarks, in order.
    events: Vec<StreamEvent>,
}

/// The files of every member, made as each is met.
struct Members<'a> {
    asked: &'a Asked,
    err: &'a mut dyn Write,
    input: oadec_engine::output::OutputGuard,
    by_id: BTreeMap<u8, Member>,
    /// The fill of a hybrid-transform coupling channel, where given, and the
    /// dither, until the first member has opened and the fill is said
    /// ([`crate::args::aht_coupling_fill_said`]).
    aht_coupling_fill: Option<(Option<oadec_eac3::frame::AhtCouplingFill>, bool)>,
}

impl std::fmt::Debug for Members<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Members")
    }
}

impl Members<'_> {
    fn member(&mut self, id: u8) -> Result<&mut Member> {
        self.by_id
            .get_mut(&id)
            .with_context(|| format!("member {id} was not opened"))
    }
}

impl EverySink for Members<'_> {
    fn open(&mut self, id: u8) -> Result<()> {
        let mut out = PcmFile::deferred(
            &file_of(self.asked, id),
            self.asked.form,
            self.input.clone(),
        );
        if self.asked.output.extension().is_none() {
            out.ends_in_a_label();
        }
        out.of_member(id);
        self.input.record().member(id);
        self.by_id.insert(
            id,
            Member {
                out,
                events: Vec::new(),
            },
        );
        Ok(())
    }

    fn event(&mut self, id: u8, event: &StreamEvent) -> Result<()> {
        match event {
            StreamEvent::Finding(f) => {
                crate::events::finding(f, Some(event_member(self.asked.every, id)))
            }
            StreamEvent::ConfigChange { what, policy, .. } => {
                crate::events::warning(
                    "layout_change",
                    what,
                    Some(event_member(self.asked.every, id)),
                );
                if *policy == LayoutChange::Stop {
                    self.member(id)?.out.ends_early(Cut::Layout);
                }
            }
            _ => {}
        }
        if let StreamEvent::Remark(line) = event {
            // what the decode of one says, said of its member
            let noun = noun(self.asked.every);
            let line = match line.strip_prefix("warning: ") {
                Some(rest) => format!("warning: {noun} {id}: {rest}"),
                None => format!("{noun} {id}: {line}"),
            };
            writeln!(self.err, "{line}")?;
            return Ok(());
        }
        if let StreamEvent::Opened { format, .. } = event
            && let Some((fill, dither)) = self.aht_coupling_fill.take()
        {
            crate::args::say_threads_do_nothing(self.err, self.asked.threads_given)?;
            crate::args::say_aht_coupling_fill(self.err, fill, format.is_ac3_family(), dither)?;
        }
        let member = self.member(id)?;
        if let StreamEvent::Opened {
            layout,
            rate,
            names,
            masks,
            ..
        } = event
        {
            member.out.channel_names(names, masks);
            if let Err(e) = member.out.begin(layout.spec(*rate)) {
                say_not_taken_back(member.out.given_up(), &mut io::stderr())?;
                return Err(e.into());
            }
        }
        member.events.push(event.clone());
        Ok(())
    }

    fn pcm(&mut self, id: u8, frame: PcmFrame<'_>) -> Result<()> {
        let member = self.member(id)?;
        if frame.bytes.is_empty() {
            member.out.left_out();
        }
        if let Err(e) = member.out.write(frame.bytes) {
            say_not_taken_back(member.out.given_up(), &mut io::stderr())?;
            return Err(e.into());
        }
        Ok(())
    }
}

/// Says the lines of the files a member's failed write could not take back,
/// as it fails, on standard error itself: the remarks of the run may hold a
/// line back ([`oadec_engine::api::JocCompat`]), and these come where the
/// failure does.
fn say_not_taken_back(lines: Vec<String>, stderr: &mut dyn Write) -> io::Result<()> {
    for line in lines {
        writeln!(stderr, "{line}")?;
    }
    Ok(())
}

/// How the output of a member ended.
struct Ending {
    end: io::Result<()>,
    /// The lines to say of its files at once.
    lines: Vec<String>,
    /// What its summary says, but for what is in `lines`.
    said: Vec<String>,
}

/// Ends the output of a member. Where it was `undecoded` past some sample,
/// what came before is kept as partial.
fn end_of(out: &mut PcmFile, undecoded: bool) -> Ending {
    let end = if undecoded { Ok(()) } else { out.finish() };
    let lines = out.given_up();
    let mut said = out.said();
    said.retain(|line| !lines.contains(line));
    Ending { end, lines, said }
}

/// Runs the decode of every member, says what it says, and returns the
/// combined exit code.
pub(crate) fn decode(asked: &Asked, err: &mut dyn Write) -> Result<ExitCode> {
    let mut input = if asked.file.as_os_str() == STDIN {
        oadec_engine::output::OutputGuard::for_stdin()?
    } else {
        oadec_engine::output::OutputGuard::default()
    };
    let (file, name, size) = if asked.file.as_os_str() == STDIN {
        piped_stdin()?;
        (None, STDIN_NAME.to_string(), None)
    } else {
        let name = asked.file.display().to_string();
        let file = File::open(&asked.file).with_context(|| format!("opening {name}"))?;
        input = oadec_engine::output::OutputGuard::for_open_input(&file)
            .with_context(|| format!("opening {name}"))?;
        let size = file.metadata().ok().map(|m| m.len());
        (Some(file), name, size)
    };
    crate::samples::check_reports(
        &input,
        asked.report.as_deref(),
        asked.pipeline_stats.as_deref(),
    )?;
    let crate::Opened {
        reader,
        name,
        watcher,
        track,
    } = crate::opened(file, name, Arc::new(Terminal))?;
    if let Some(track) = &track {
        input = input.of_track(track);
    }
    let options = StreamOptions {
        name: name.clone(),
        pcm: asked.pcm.clone(),
        // each member keeps the layout of its first group, as the decode of
        // one to a file does
        on_layout_change: None,
        wave: asked.form.container.states_the_channels(),
        split: asked.form.split,
        watcher: Some(watcher),
        size,
    };
    crate::outcome::recorded_in(input.record());
    let reader = input.follow(reader);
    let mut members = Members {
        asked,
        err,
        input: input.clone(),
        by_id: BTreeMap::new(),
        aht_coupling_fill: Some((asked.fill_given, asked.pcm.dither)),
    };
    let end = decode_reader_every(reader, options, asked.every, &mut members)?;
    let Members { by_id, err, .. } = members;
    let mut finished = BTreeMap::new();
    let mut written = BTreeMap::new();
    for (id, mut member) in by_id {
        // a file that cannot be finished is its member's failure, and what
        // it could not take back is said as it fails
        let undecoded = end
            .members
            .iter()
            .any(|(of, end)| *of == id && matches!(end, MemberEnd::Failed { .. }));
        let Ending { end, lines, said } = end_of(&mut member.out, undecoded);
        say_not_taken_back(lines, &mut io::stderr())?;
        finished.insert(id, end);
        written.insert(
            id,
            Written {
                events: member.events,
                files: member.out.paths().to_vec(),
                said,
                clipped: member.out.clipping(),
            },
        );
    }
    let mut members: Vec<(u8, MemberEnd)> = end
        .members
        .into_iter()
        .map(|(id, member)| match (member, finished.remove(&id)) {
            (MemberEnd::Ended(end), Some(Err(e))) => (
                id,
                MemberEnd::Failed {
                    error: anyhow::Error::new(e)
                        .context(format!("writing {}", file_of(asked, id).display())),
                    samples: end.samples,
                },
            ),
            (member, _) => (id, member),
        })
        .collect();
    if let Some(track) = &track {
        for line in track.said() {
            writeln!(err, "{line}")?;
        }
        for (_, member) in &mut members {
            if let MemberEnd::Ended(end) = member {
                track.note(&mut end.findings);
            }
        }
        crate::tell_of_the_file(track);
    }
    for (id, member) in &members {
        match member {
            MemberEnd::Ended(end) => {
                input.record().found(Some(*id), &end.findings);
                input.record().dropped_delay(Some(*id), end.dropped_delay());
            }
            MemberEnd::Failed { .. } => input.record().member(*id),
        }
    }
    if let Some(path) = &asked.pipeline_stats {
        let stats = json!({
            "queue_bound": end.queue.bound,
            "queue_high_water": end.queue.high_water,
            "bytes_read": end.bytes,
            "opened": 1,
            "units_waiting_bound": end.queue.units_bound,
            "units_waiting_high_water": end.queue.units_high_water,
        });
        crate::samples::write_report(&input, path, format!("{stats:#}\n").as_bytes())?;
    }
    let unassigned_crc = end.unassigned_crc_syncframes;
    let combined = combined_exit_code(
        members
            .iter()
            .map(|(_, m)| m.exit_code())
            .chain((unassigned_crc > 0).then_some(7)),
    );
    if crate::events::active() {
        for (id, member) in &members {
            if let MemberEnd::Failed { error, .. } = member {
                crate::events::member_error(error.as_ref(), event_member(asked.every, *id));
            }
            if let MemberEnd::Ended(end) = member {
                for &(kind, count) in end.unlisted() {
                    crate::events::unlisted(kind, count, Some(event_member(asked.every, *id)));
                }
            }
            let packed = match member {
                MemberEnd::Ended(end) => end.clipped_samples(),
                MemberEnd::Failed { .. } => 0,
            };
            let count = packed
                + written
                    .get(id)
                    .and_then(|w| w.clipped)
                    .map_or(0, |c| c.samples);
            crate::events::clipping(count, packed, Some(event_member(asked.every, *id)));
        }
    }
    if unassigned_crc > 0 {
        input.record().fault();
    }
    let mut report = report(
        &name,
        asked,
        input.record(),
        end.format.name(),
        end.bytes,
        &members,
        &written,
        combined,
    );
    if let Some(track) = &track {
        report["track"] = track.to_json();
    }
    if unassigned_crc > 0 {
        report["unassigned_crc_syncframes"] = json!(unassigned_crc);
        writeln!(
            err,
            "integrity: {unassigned_crc} E-AC-3 syncframes concealed without a programme report"
        )?;
    }
    let printed = asked
        .report
        .as_ref()
        .is_some_and(|path| path.as_os_str() == crate::pipe::STDOUT);
    if let Some(path) = &asked.report {
        let text = format!("{report:#}\n");
        if printed {
            crate::outcome::document(text);
        } else {
            crate::samples::write_report(&input, path, text.as_bytes())?;
        }
    }
    if asked.json {
        // the files and what was clipped are said on stderr with the report
        // too, of their member: a clipped sample is never left unsaid (K45)
        let noun = noun(asked.every);
        for (id, w) in &written {
            for line in &w.said {
                let line = match line.strip_prefix("warning: ") {
                    Some(rest) => format!("warning: {noun} {id}: {rest}"),
                    None => format!("{noun} {id}: {line}"),
                };
                writeln!(err, "{line}")?;
            }
        }
        crate::outcome::document(format!("{report}\n"));
        return Ok(ExitCode::from(combined));
    }
    let noun = noun(asked.every);
    let mut stdout = io::stdout();
    let mut summary_err = io::stderr();
    let out: &mut dyn Write = if printed || crate::events::stdout() {
        &mut summary_err
    } else {
        &mut stdout
    };
    for (id, member) in &members {
        // where its file is; the files of a split output are said below
        let file = match written.get(id).map(|w| w.files.as_slice()) {
            Some([file]) if !asked.form.split => file.clone(),
            _ => file_of(asked, *id),
        };
        writeln!(err, "{noun} {id}: {}", file.display())?;
        match member {
            MemberEnd::Ended(end) => {
                end.print_summary(out, &mut *err)?;
                for line in written.get(id).map_or(&[][..], |w| w.said.as_slice()) {
                    writeln!(err, "{line}")?;
                }
                end.report_findings(&mut *err)?;
            }
            MemberEnd::Failed { error, .. } => writeln!(err, "error: {error:#}")?,
        }
    }
    if combined == 0 {
        writeln!(err, "done")?;
    }
    Ok(ExitCode::from(combined))
}

/// What was written of a member, as its file closed.
struct Written {
    /// What the report lists of it: everything but the remarks, in order.
    events: Vec<StreamEvent>,
    /// Its file, or the file of each channel of a split output.
    files: Vec<PathBuf>,
    /// What it says after its summary.
    said: Vec<String>,
    clipped: Option<Clipping>,
}

/// The report of a decode of every member, as `--json` and `--report` write
/// it: the stream, every member by its id in ascending order, and the
/// combined exit code. Each member's entry is the report of its decode alone
/// ([`crate::samples::report`]), its `parts` its file, with its `id` and
/// `file`; a member whose decode could not go on has its `id`, `file`,
/// `error`, the samples it wrote, the verdict `failed` and exit code 2. It
/// holds no time, so the report of a stream is the same on every run.
#[allow(
    clippy::too_many_arguments,
    reason = "the stream, what was asked of it and what every member came to"
)]
fn report(
    name: &str,
    asked: &Asked,
    record: &Record,
    format: &str,
    bytes: u64,
    members: &[(u8, MemberEnd)],
    written: &BTreeMap<u8, Written>,
    combined: u8,
) -> Value {
    let entries: Vec<Value> = members
        .iter()
        .map(|(id, member)| {
            let file = file_of(asked, *id);
            let written = written.get(id);
            let mut entry = match member {
                MemberEnd::Ended(end) => {
                    let mut entry = crate::samples::report(
                        name,
                        asked.form,
                        end,
                        written.map_or(&[][..], |w| w.events.as_slice()),
                        written.map_or(std::slice::from_ref(&file), |w| w.files.as_slice()),
                        end.verdict(),
                    );
                    if let Some(c) = written.and_then(|w| w.clipped) {
                        entry["clipped"] = crate::samples::clipped_json(&c);
                    }
                    entry
                }
                MemberEnd::Failed { error, samples } => json!({
                    "stream": name,
                    "samples": samples,
                    "error": format!("{error:#}"),
                    "verdict": "failed",
                    "exit_code": member.exit_code(),
                }),
            };
            entry["id"] = json!(id);
            entry["file"] = json!(file.display().to_string());
            entry["delivery"] = record.delivery_of(*id).to_json();
            entry
        })
        .collect();
    let key = match asked.every {
        Every::Programmes => "programmes",
        Every::Presentations => "presentations",
    };
    let mut report = json!({
        "stream": name,
        "format": format,
        "bytes": bytes,
        "combined_exit_code": combined,
        "delivery": record.delivery().to_json(),
    });
    report[key] = Value::Array(entries);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The output of a member that could not be decoded further is partial,
    /// and that of one decoded to its end is not.
    #[test]
    fn r19_p1_a_member_not_decoded_further_is_partial() {
        use oadec_engine::api::{WavSample, WavSpec};
        let dir = std::env::temp_dir().join(format!("oadec-member-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, partial) = (dir.join("o.wav"), dir.join("o.partial.wav"));
        for undecoded in [true, false] {
            std::fs::write(&path, b"old").unwrap();
            let form = PcmForm::of(oadec_engine::output::Container::Wav);
            let mut out = PcmFile::create_as(&path, form).unwrap();
            let spec = WavSpec {
                channels: 1,
                rate: 48_000,
                mask: 0x4,
                sample: WavSample::Int24,
            };
            out.begin(spec).unwrap();
            out.write(&[1, 2, 3]).unwrap();
            let Ending { end, lines, said } = end_of(&mut out, undecoded);
            assert!(end.is_ok());
            assert!(said.is_empty(), "said twice: {said:?}");
            assert_eq!(lines.len(), usize::from(undecoded), "{lines:?}");
            let mut said = Vec::new();
            say_not_taken_back(lines, &mut said).unwrap();
            let said = String::from_utf8(said).unwrap();
            let name = partial.display().to_string();
            assert_eq!(said.trim_end().ends_with(&name), undecoded, "{said}");
            assert_eq!(std::fs::read(&path).unwrap() == b"old", undecoded);
            assert_eq!(partial.exists(), undecoded);
            let _ = std::fs::remove_file(&partial);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The meaning of a code orders it, not its number: 2 before 7 before 4
    /// before 0, whatever order the members come in.
    #[test]
    fn the_combined_exit_code_is_the_weightiest_meaning_and_not_the_largest_number() {
        for (codes, want) in [
            (vec![], 0),
            (vec![0], 0),
            (vec![0, 0, 0], 0),
            (vec![4, 0], 4),
            (vec![0, 4, 7], 7),
            (vec![7, 4], 7),
            (vec![7, 2], 2),
            (vec![2, 7, 4, 0], 2),
            (vec![0, 2], 2),
            (vec![4, 2], 2),
        ] {
            assert_eq!(combined_exit_code(codes.clone()), want, "{codes:?}");
        }
    }

    #[test]
    fn a_programme_is_a_number_to_seven_or_all() {
        use std::str::FromStr;
        assert_eq!(ProgrammeArg::from_str("all"), Ok(ProgrammeArg::All));
        assert_eq!(ProgrammeArg::from_str("0"), Ok(ProgrammeArg::One(0)));
        assert_eq!(ProgrammeArg::from_str("7"), Ok(ProgrammeArg::One(7)));
        for bad in ["8", "-1", "every", "", "0x1"] {
            assert!(ProgrammeArg::from_str(bad).is_err(), "{bad}");
        }
    }
}
