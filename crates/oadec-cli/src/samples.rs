//! `decode --format pcm|wav`: the samples of a stream, read once as it
//! arrives.
//!
//! The stream is read once, from its file or from standard input, by
//! [`oadec_engine::stream::decode_reader`], and the samples go to a file or
//! to standard output unit by unit (`docs/streaming.md`). What the run says
//! is what a decode to a file has always said, on the same streams: the
//! summary, the warnings and the verdict on stderr, and the report of the
//! pass of an AC-3 family decode on stdout, which goes to stderr instead when
//! the samples take stdout.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use oadec_engine::api::{PcmFile, PcmOptions, PcmSink, Verdict};
use oadec_engine::integrity::{OutputFile, Reason, Record, WrittenOutput};
use oadec_engine::output::{Clipping, Converter, Cut, NewFile, PcmForm};
use oadec_engine::source::{STDIN, STDIN_NAME, piped_stdin};
use oadec_engine::stream::{
    LayoutChange, PcmFrame, StreamEnd, StreamEvent, StreamOptions, StreamSink, decode_reader,
    stream_wave_header,
};
use serde_json::{Value, json};

use crate::pipe::{self, EXIT_RECEIVER_CLOSED};
use crate::progress::Terminal;

/// What a decode to samples is asked.
#[derive(Debug)]
pub(crate) struct Asked {
    /// The stream: a path, or `-` for standard input.
    pub file: PathBuf,
    /// The output: a path, or `-` for standard output.
    pub output: PathBuf,
    /// The container, the samples and the files written.
    pub form: PcmForm,
    pub pcm: PcmOptions,
    /// The fill `--aht-coupling-fill` names, where it is given: what the
    /// decode takes is in `pcm`, and only a fill that is named is said.
    pub fill_given: Option<oadec_eac3::frame::AhtCouplingFill>,
    pub on_layout_change: Option<LayoutChange>,
    /// The report as JSON instead of the summary in text.
    pub json: bool,
    /// Where the JSON report is written as well; `-` is stdout.
    pub report: Option<PathBuf>,
    /// Where the use of the queue is written.
    pub pipeline_stats: Option<PathBuf>,
}

/// Where the samples go.
enum Target {
    /// Files: the one named, and the parts after it where a change of
    /// layout was followed.
    File(Box<Parts>),
    /// Standard output, and the conversion of the samples where another
    /// sample format is asked for.
    Stdout(BufWriter<io::StdoutLock<'static>>, Option<Converter>),
}

/// The files of a decode to a file.
///
/// The first part is made at the named output when the first samples tell
/// its shape.
/// With `--on-layout-change split`, each change of layout the decode
/// followed closes the file being written and opens the next part, named by
/// [`part_name`], with a header of its own; a TrueHD presentation a change
/// takes away closes its part, and the change that brings it back opens the
/// next.
struct Parts {
    name: PathBuf,
    form: PcmForm,
    input: oadec_engine::output::OutputGuard,
    file: Option<PcmFile>,
    /// The parts closed, which take their names together once the last is
    /// ([`Parts::finish`]).
    closed: Vec<PcmFile>,
    /// The parts opened.
    opened: usize,
    /// The files, in order, once they have their names: each part's, or a
    /// split output's file of each channel.
    made: Vec<PathBuf>,
    /// What the parts said of themselves once closed.
    said: Vec<String>,
    /// What the conversion of every part clipped.
    clipped: Option<Clipping>,
    /// Writing a part failed: the making of its file, a write, or its
    /// closing.
    failed: bool,
    /// A line for each file taken back that could not be removed, in the
    /// order they were tried, until the error of the failure takes them
    /// ([`Parts::given_up`]).
    not_taken_back: Vec<String>,
    /// Where the part being written begins, as a sample of its rate
    /// counted from the first of the stream: the time reference of its
    /// `bext` chunk.
    first: u64,
    /// The rate of the part being written.
    rate: u32,
    /// Bytes of a sample of every channel, as the decode hands them over.
    frame_bytes: usize,
    /// Samples of the part being written, per channel.
    written: u64,
}

/// Bytes of a sample of every channel of samples shaped as `spec`.
fn frame_bytes(spec: oadec_engine::api::WavSpec) -> usize {
    usize::from(spec.channels) * spec.sample.bytes()
}

/// The name of part `k`, counted from 1, of an output named `name`: the
/// name itself for the first part, and for the others the part's number in
/// three digits before the extension, or after the name where it has none:
/// `out.wav`, `out.002.wav`, `out.003.wav`; `out`, `out.002`.
pub(crate) fn part_name(name: &Path, k: usize) -> PathBuf {
    if k <= 1 {
        return name.to_path_buf();
    }
    match (name.file_stem(), name.extension()) {
        (Some(stem), Some(ext)) => {
            let mut file = stem.to_os_string();
            file.push(format!(".{k:03}."));
            file.push(ext);
            name.with_file_name(file)
        }
        _ => {
            let mut file = name.as_os_str().to_os_string();
            file.push(format!(".{k:03}"));
            PathBuf::from(file)
        }
    }
}

impl Parts {
    fn new(name: &Path, form: PcmForm, input: oadec_engine::output::OutputGuard) -> Self {
        Self {
            name: name.to_path_buf(),
            form,
            file: Some(PcmFile::deferred(name, form, input.clone())),
            input,
            closed: Vec::new(),
            opened: 1,
            made: Vec::new(),
            said: Vec::new(),
            clipped: None,
            failed: false,
            not_taken_back: Vec::new(),
            first: 0,
            rate: 0,
            frame_bytes: 0,
            written: 0,
        }
    }

    /// The first part begins, shaped as `spec`, at the sample `first` of
    /// the stream.
    fn open(
        &mut self,
        spec: oadec_engine::api::WavSpec,
        names: &[String],
        masks: &[u32],
        first: u64,
    ) -> Result<()> {
        (self.first, self.rate, self.frame_bytes) = (first, spec.rate, frame_bytes(spec));
        let file = self.file()?;
        file.channel_names(names, masks);
        file.first_sample(first);
        file.begin(spec)?;
        Ok(())
    }

    /// Writes samples of the part being written.
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let file = self.file()?;
        if bytes.is_empty() {
            file.left_out();
        }
        file.write(bytes)?;
        self.written += (bytes.len() / self.frame_bytes.max(1)) as u64;
        Ok(())
    }

    /// The part being written ends.
    fn close(&mut self) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            if let Err(e) = file.seal() {
                self.failed = true;
                // it took itself back
                self.not_taken_back.extend(file.given_up());
                return Err(e.into());
            }
            if let Some(c) = file.clipping() {
                self.clipped = Some(match self.clipped {
                    Some(all) => Clipping {
                        samples: all.samples + c.samples,
                        peak: all.peak.max(c.peak),
                        ..c
                    },
                    None => c,
                });
            }
            self.closed.push(file);
        }
        Ok(())
    }

    /// Every sample is in: the parts take their names together, or are all
    /// kept as partial, where the decode was cut or the input ends inside a
    /// unit: a part alone is no whole programme.
    fn finish(&mut self) -> Result<()> {
        self.close()?;
        let mut parts: Vec<&mut PcmFile> = self.closed.iter_mut().collect();
        let finished = PcmFile::finish_together(&mut parts);
        for part in &mut self.closed {
            self.made.extend_from_slice(part.paths());
            self.said.extend(part.files_said());
            self.not_taken_back.extend(part.given_up());
        }
        self.said
            .extend(self.closed.iter().filter_map(PcmFile::partial_said));
        self.failed |= self.closed.iter().any(PcmFile::failed);
        Ok(finished?)
    }

    /// The decode stops before the stream ends, and `why`.
    fn ends_early(&mut self, why: Cut) {
        if let Some(file) = self.file.as_mut().or(self.closed.last_mut()) {
            file.ends_early(why);
        }
    }

    /// The next part begins, shaped as `spec`, its channels named `names`
    /// and marked `masks`: what the files of a split part are named by. The
    /// decode left out `dropped` samples between the two.
    fn next(
        &mut self,
        spec: oadec_engine::api::WavSpec,
        names: &[String],
        masks: &[u32],
        dropped: u64,
    ) -> Result<()> {
        self.close()?;
        self.opened += 1;
        let name = part_name(&self.name, self.opened);
        // where the samples before it end, at its rate: exact where the
        // rate stays, rounded to the nearest sample where it changes
        let end = self.first + self.written + dropped;
        let first = if self.rate == 0 || self.rate == spec.rate {
            end
        } else {
            let (old, new) = (u128::from(self.rate), u128::from(spec.rate));
            ((u128::from(end) * new + old / 2) / old) as u64
        };
        (self.first, self.rate, self.frame_bytes, self.written) =
            (first, spec.rate, frame_bytes(spec), 0);
        let mut file = PcmFile::deferred(&name, self.form, self.input.clone());
        if self.name.extension().is_none() {
            // `out.002` of `out`: its number is no extension (docs/output.md)
            file.labels_after_the_name();
        }
        file.channel_names(names, masks);
        file.first_sample(first);
        let begun = file.begin(spec);
        self.file = Some(file);
        Ok(begun?)
    }

    /// Whether writing a part failed: then every part goes.
    fn failed(&self) -> bool {
        self.failed || self.file.as_ref().is_some_and(PcmFile::failed)
    }

    /// The decode failed. A refusal, and a stream that holds nothing
    /// (`gone`), leave no file. Where a write failed, every part goes.
    /// Where the stream failed, the parts are kept as partial; a close that
    /// fails is a failed write, and takes back every part (docs/output.md).
    /// Parts that are finished stay as they are.
    fn end_failed(&mut self, gone: bool) {
        if !gone && !self.failed() && self.made.is_empty() {
            self.ends_early(Cut::Decode);
            if self.finish().is_ok() {
                self.not_taken_back.append(&mut self.said);
            }
        }
        if gone || self.failed() {
            self.take_back();
        }
    }

    /// Takes every part back, the one being written and those closed.
    fn take_back(&mut self) {
        if let Some(mut file) = self.file.take() {
            file.nothing();
            self.not_taken_back.extend(file.given_up());
        }
        for mut file in self.closed.drain(..) {
            file.nothing();
            self.not_taken_back.extend(file.given_up());
        }
    }

    /// The decode failed and the parts were dealt with
    /// ([`Parts::end_failed`]): a line for each file that could not be
    /// taken back, for the error to carry.
    fn given_up(&mut self) -> Vec<String> {
        std::mem::take(&mut self.not_taken_back)
    }

    fn file(&mut self) -> Result<&mut PcmFile> {
        self.file
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("samples came where no part of the output was open"))
    }
}

impl Drop for Parts {
    /// A file taken back that could not be removed, and that no error
    /// took, is said here, where nothing else could say it.
    #[allow(
        clippy::print_stderr,
        reason = "a file left behind is said, and a drop has no caller to tell"
    )]
    fn drop(&mut self) {
        for line in self.given_up() {
            eprintln!("{line}");
        }
    }
}

/// The samples that went to standard output.
#[derive(Default)]
struct Streamed {
    /// 0 until the output opened.
    rate: u32,
    frame_bytes: u64,
    /// Bytes of the samples, as the decode handed them over.
    taken: u64,
    /// Whether the decode came to samples, written or left out as was asked.
    sampled: bool,
    cut: Option<Reason>,
}

impl Streamed {
    /// Records the output as that of a file is: one that did not open, or was
    /// cut before its first sample, is none.
    fn record(&self, record: &Record) {
        if self.rate == 0 || (!self.sampled && self.cut.is_some()) {
            return;
        }
        let file = OutputFile {
            asked: pipe::STDOUT.into(),
            path: pipe::STDOUT.into(),
            partial: None,
        };
        let output = WrittenOutput {
            files: vec![file],
            samples: self.taken / self.frame_bytes.max(1),
            rate: self.rate,
            cut: self.cut,
        };
        record.written(None, output);
    }
}

/// What the samples and the events of a decode are written to.
struct Sink<'a> {
    target: Target,
    form: PcmForm,
    /// The samples converted for standard output.
    converted: Vec<u8>,
    /// Where a remark of the decode is said.
    err: &'a mut dyn Write,
    /// What the report lists: everything but the remarks, in order.
    events: Vec<StreamEvent>,
    /// Bytes written to standard output.
    written: u64,
    /// The samples of standard output, as they are recorded.
    streamed: Streamed,
    /// The fill of a hybrid-transform coupling channel, where given, and the
    /// dither, until the stream has told what it is and the fill is said
    /// ([`crate::args::aht_coupling_fill_said`]).
    aht_coupling_fill: Option<(Option<oadec_eac3::frame::AhtCouplingFill>, bool)>,
}

impl Sink<'_> {
    fn stdout_error(e: io::Error) -> anyhow::Error {
        anyhow::Error::new(e).context("writing the samples to standard output")
    }

    /// Every sample is in.
    fn finish(&mut self) -> Result<()> {
        match &mut self.target {
            Target::File(parts) => parts.finish()?,
            Target::Stdout(out, _) => out.flush().map_err(Self::stdout_error)?,
        }
        Ok(())
    }

    /// What the output says of itself after the summary: the files of a
    /// split output, and what a conversion clipped.
    fn said(&self) -> Vec<String> {
        let (mut said, clipped) = match &self.target {
            Target::File(parts) => (parts.said.clone(), parts.clipped),
            Target::Stdout(_, converter) => (Vec::new(), converter.and_then(|c| c.clipping())),
        };
        said.extend(clipped.and_then(|c| c.said()));
        said
    }

    /// What a conversion clipped, where floats became integers.
    fn clipped(&self) -> Option<Clipping> {
        match &self.target {
            Target::File(parts) => parts.clipped,
            Target::Stdout(_, converter) => converter.and_then(|c| c.clipping()),
        }
    }
}

impl std::fmt::Debug for Sink<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sink")
    }
}

impl StreamSink for Sink<'_> {
    fn event(&mut self, event: &StreamEvent) -> Result<()> {
        match event {
            StreamEvent::Remark(line) => {
                writeln!(self.err, "{line}")?;
                return Ok(());
            }
            StreamEvent::Opened {
                format,
                layout,
                rate,
                names,
                masks,
                first_sample,
            } => {
                if let Some((fill, dither)) = self.aht_coupling_fill.take() {
                    crate::args::say_aht_coupling_fill(
                        self.err,
                        fill,
                        format.is_ac3_family(),
                        dither,
                    )?;
                }
                let spec = layout.spec(*rate);
                match &mut self.target {
                    Target::File(parts) => parts.open(spec, names, masks, *first_sample)?,
                    Target::Stdout(out, converter) => {
                        let written = self.form.written(spec);
                        *converter = Converter::new(spec.sample, written.sample);
                        self.streamed.rate = spec.rate;
                        self.streamed.frame_bytes = frame_bytes(spec) as u64;
                        if self.form.container.states_the_channels() {
                            let header = stream_wave_header(written);
                            out.write_all(&header).map_err(Self::stdout_error)?;
                            self.written += header.len() as u64;
                        }
                    }
                }
            }
            StreamEvent::ConfigChange {
                policy: LayoutChange::Split,
                what,
                new,
                new_rate,
                new_names,
                new_masks,
                dropped_delay,
                ..
            } => {
                crate::events::warning("layout_change", what, None);
                if let Target::File(parts) = &mut self.target {
                    match (new, new_rate) {
                        (Some(layout), Some(rate)) => {
                            let spec = layout.spec(*rate);
                            parts.next(spec, new_names, new_masks, *dropped_delay)?;
                        }
                        _ => parts.close()?,
                    }
                }
            }
            StreamEvent::Finding(f) => crate::events::finding(f, None),
            StreamEvent::ConfigChange { what, policy, .. } => {
                crate::events::warning("layout_change", what, None);
                if *policy == LayoutChange::Stop {
                    match &mut self.target {
                        Target::File(parts) => parts.ends_early(Cut::Layout),
                        Target::Stdout(..) => {
                            self.streamed.cut = Some(Reason::Cut(Cut::Layout));
                        }
                    }
                }
            }
        }
        self.events.push(event.clone());
        Ok(())
    }

    fn pcm(&mut self, frame: PcmFrame<'_>) -> Result<()> {
        match &mut self.target {
            Target::File(parts) => parts.write(frame.bytes)?,
            Target::Stdout(out, converter) => {
                let bytes = match converter {
                    Some(c) => {
                        self.converted.clear();
                        c.convert(frame.bytes, &mut self.converted);
                        &self.converted[..]
                    }
                    None => frame.bytes,
                };
                out.write_all(bytes).map_err(Self::stdout_error)?;
                self.written += bytes.len() as u64;
                self.streamed.taken += frame.bytes.len() as u64;
                self.streamed.sampled = true;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Target::Stdout(out, _) = &mut self.target {
            out.flush().map_err(Self::stdout_error)?;
        }
        Ok(())
    }
}

/// Runs the decode, says what it says, and returns the exit code.
pub(crate) fn decode(asked: Asked, err: &mut dyn Write) -> Result<ExitCode> {
    let to_stdout = asked.output.as_os_str() == pipe::STDOUT;
    let stdin = if asked.file.as_os_str() == STDIN {
        Some(piped_stdin()?)
    } else {
        None
    };
    let has_sidecars = asked
        .report
        .as_ref()
        .is_some_and(|p| p.as_os_str() != pipe::STDOUT)
        || asked.pipeline_stats.is_some();
    let mut input = if stdin.is_some() {
        oadec_engine::output::OutputGuard::for_stdin()?
    } else {
        oadec_engine::output::OutputGuard::default()
    };
    let (file, name, size) = match stdin {
        Some(_) => (None, STDIN_NAME.to_string(), None),
        None => {
            let name = asked.file.display().to_string();
            let file = File::open(&asked.file).with_context(|| format!("opening {name}"))?;
            if !to_stdout || has_sidecars {
                input = oadec_engine::output::OutputGuard::for_open_input(&file)
                    .with_context(|| format!("opening {name}"))?;
            }
            let size = file.metadata().ok().map(|m| m.len());
            (Some(file), name, size)
        }
    };
    check_reports(
        &input,
        asked.report.as_deref(),
        asked.pipeline_stats.as_deref(),
    )?;
    crate::outcome::recorded_in(input.record());
    let crate::Opened {
        reader,
        name,
        watcher,
        track,
    } = crate::opened(file, name, Arc::new(Terminal))?;
    if let Some(track) = &track {
        input = input.of_track(track);
    }
    // the guard of an output to a file looks at the end of a file input; the
    // samples of a pipe have none
    let reader = input.follow(reader);
    let target = if to_stdout {
        Target::Stdout(BufWriter::with_capacity(1 << 20, io::stdout().lock()), None)
    } else {
        Target::File(Box::new(Parts::new(
            &asked.output,
            asked.form,
            input.clone(),
        )))
    };
    let options = StreamOptions {
        name: name.clone(),
        pcm: asked.pcm.clone(),
        // a receiver of headerless samples is never told their width changed
        on_layout_change: asked
            .on_layout_change
            .or(to_stdout.then_some(LayoutChange::Stop)),
        wave: asked.form.container.states_the_channels(),
        split: asked.form.split,
        watcher: Some(watcher),
        size,
    };
    let mut sink = Sink {
        target,
        form: asked.form,
        converted: Vec::new(),
        err,
        events: Vec::new(),
        written: 0,
        streamed: Streamed::default(),
        aht_coupling_fill: Some((asked.fill_given, asked.pcm.dither)),
    };
    let decoded = decode_reader(reader, options, &mut sink).and_then(|end| {
        sink.finish()?;
        if sink.streamed.cut.is_none() && input.input_is_cut() {
            sink.streamed.cut = Some(Reason::Cut(Cut::Input));
        }
        Ok(end)
    });
    if to_stdout {
        if let Err(e) = &decoded {
            sink.streamed.cut = Some(if pipe::receiver_closed(e) {
                Reason::ReceiverClosed
            } else {
                Reason::Cut(Cut::Decode)
            });
        }
        sink.streamed.record(input.record());
    }
    let mut end = match decoded {
        Ok(end) => end,
        Err(e) if to_stdout && pipe::receiver_closed(&e) => {
            writeln!(
                sink.err,
                "stopped: the receiver closed standard output after {} bytes",
                sink.written
            )?;
            let chain = [pipe::RECEIVER_CLOSED.to_owned()];
            crate::outcome::failed("receiver_closed", &chain, EXIT_RECEIVER_CLOSED);
            return Ok(ExitCode::from(EXIT_RECEIVER_CLOSED));
        }
        Err(e) => {
            // A refusal takes back any parts this run opened. A write that
            // failed takes back every part (docs/output.md).
            let (gone, e) = match oadec_engine::Error::from(e) {
                oadec_engine::Error::Refused(e) | oadec_engine::Error::NoStream(e) => (true, e),
                oadec_engine::Error::Io(e) | oadec_engine::Error::Stream(e) => (false, e),
            };
            let lines = match &mut sink.target {
                Target::File(parts) => {
                    parts.end_failed(gone);
                    parts.given_up()
                }
                Target::Stdout(..) => Vec::new(),
            };
            // what could not be taken back is said before the error
            return Err(oadec_engine::output::carrying(e, lines));
        }
    };
    if let Some(track) = &track {
        for line in track.said() {
            writeln!(sink.err, "{line}")?;
        }
        track.note(&mut end.findings);
        crate::tell_of_the_file(track);
    }
    input.record().found(None, &end.findings);
    input.record().dropped_delay(None, end.dropped_delay());
    let parts = match &sink.target {
        Target::File(parts) => parts.made.clone(),
        Target::Stdout(..) => Vec::new(),
    };
    let said = sink.said();
    let clipped = sink.clipped();
    if crate::events::active() {
        let packed = end.clipped_samples();
        crate::events::clipping(packed + clipped.map_or(0, |c| c.samples), packed, None);
        for &(kind, count) in end.unlisted() {
            crate::events::unlisted(kind, count, None);
        }
    }
    let Sink { events, err, .. } = sink;
    if let Some(path) = &asked.pipeline_stats {
        let stats = json!({
            "queue_bound": end.queue.bound,
            "queue_high_water": end.queue.high_water,
            "bytes_read": end.bytes,
            "opened": 1,
            "units_waiting_bound": end.queue.units_bound,
            "units_waiting_high_water": end.queue.units_high_water,
        });
        write_report(&input, path, format!("{stats:#}\n").as_bytes())?;
    }
    let verdict = end.verdict();
    let mut report = report(&name, asked.form, &end, &events, &parts, verdict);
    if let Some(c) = clipped {
        report["clipped"] = clipped_json(&c);
    }
    report["delivery"] = input.record().delivery().to_json();
    if let Some(track) = &track {
        report["track"] = track.to_json();
    }
    let printed = asked
        .report
        .as_ref()
        .is_some_and(|path| path.as_os_str() == pipe::STDOUT);
    if let Some(path) = &asked.report {
        let text = format!("{report:#}\n");
        if printed {
            crate::outcome::document(text);
        } else {
            write_report(&input, path, text.as_bytes())?;
        }
    }
    if asked.json {
        // the files and what was clipped are said on stderr with the
        // report too: a clipped sample is never left unsaid (K45)
        for line in &said {
            writeln!(err, "{line}")?;
        }
        crate::outcome::document(format!("{report}\n"));
        return Ok(ExitCode::from(verdict.exit_code()));
    }
    // what a decode to a file prints on stdout goes to stderr when the
    // samples, the log or the report take stdout
    let mut stdout = io::stdout();
    if to_stdout || printed || crate::events::stdout() {
        let mut out = Vec::new();
        end.print_summary(&mut out, &mut *err)?;
        err.write_all(&out)?;
    } else {
        end.print_summary(&mut stdout, &mut *err)?;
    }
    for line in &said {
        writeln!(err, "{line}")?;
    }
    let verdict = end.report_findings(&mut *err)?;
    if matches!(verdict, Verdict::Clean) {
        writeln!(err, "done")?;
    }
    Ok(ExitCode::from(verdict.exit_code()))
}

pub(crate) fn check_reports(
    input: &oadec_engine::output::OutputGuard,
    report: Option<&Path>,
    stats: Option<&Path>,
) -> Result<()> {
    for path in report
        .filter(|p| p.as_os_str() != pipe::STDOUT)
        .into_iter()
        .chain(stats)
    {
        input
            .check_new_file(path)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

pub(crate) fn write_report(
    input: &oadec_engine::output::OutputGuard,
    path: &Path,
    text: &[u8],
) -> Result<()> {
    NewFile::create(path, input.clone())
        .and_then(|mut file| {
            file.write_all(text)?;
            file.finish(None)
        })
        .map(|_| ())
        .with_context(|| format!("writing {}", path.display()))
}

/// The report of a decode as `--json` and `--report` write it. It holds no
/// time, so the report of a stream is the same on every run.
pub(crate) fn report(
    name: &str,
    form: PcmForm,
    end: &StreamEnd,
    events: &[StreamEvent],
    parts: &[PathBuf],
    verdict: Verdict,
) -> Value {
    let output = events.iter().find_map(|e| match e {
        StreamEvent::Opened { layout, rate, .. } => Some(json!({
            "format": form.container.name(),
            "channels": layout.channels,
            "rate": rate,
            "mask": layout.mask,
            "sample": sample_name(form.sample.unwrap_or(layout.sample)),
        })),
        _ => None,
    });
    let layout = |l: &oadec_engine::stream::Layout| {
        json!({
            "channels": l.channels,
            "mask": l.mask,
            "sample": sample_name(l.sample),
        })
    };
    let events: Vec<Value> = events
        .iter()
        .map(|e| match e {
            StreamEvent::Opened {
                format,
                layout: l,
                rate,
                ..
            } => json!({
                "event": "opened",
                "format": format.name(),
                "layout": layout(l),
                "rate": rate,
            }),
            StreamEvent::ConfigChange {
                unit,
                byte_offset,
                what,
                policy,
                old,
                old_rate,
                new,
                new_rate,
                ..
            } => json!({
                "event": "config_change",
                "unit": unit,
                "byte_offset": byte_offset,
                "what": what,
                "policy": policy.name(),
                "old": layout(old),
                "old_rate": old_rate,
                "new": new.as_ref().map(layout),
                "new_rate": new_rate,
            }),
            StreamEvent::Finding(f) => json!({
                "event": "finding",
                "unit": f.unit,
                "byte_offset": f.byte_offset,
                "rule": f.rule,
                "message": f.message,
            }),
            StreamEvent::Remark(line) => json!({ "event": "remark", "text": line }),
        })
        .collect();
    let mut report = json!({
        "stream": name,
        "format": end.format.name(),
        "output": output,
        "samples": end.samples,
        "units": end.units,
        "bytes": end.bytes,
        "events": events,
        "parts": parts.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "findings": end.findings.entries(),
        "first_problem": end.findings.first(),
        "verdict": match verdict {
            Verdict::Clean => "clean",
            Verdict::Lossy => "lossy",
            Verdict::Faulty => "faulty",
        },
        "exit_code": verdict.exit_code(),
    });
    // said only where they were asked for
    if form.split {
        report["split_mono"] = json!(true);
    }
    if let Some(said) = end.decorrelation() {
        report["decorrelation"] = said;
    }
    let concealed = end.crc_concealed_syncframes();
    if concealed > 0 {
        report["crc_concealed_syncframes"] = json!(concealed);
    }
    let left_out = end.silence_left_out_samples();
    if left_out > 0 {
        report["silence_left_out_samples"] = json!(left_out);
    }
    report
}

/// What `--json` and `--report` say a conversion to integers clipped.
pub(crate) fn clipped_json(c: &Clipping) -> Value {
    c.to_json()
}

pub(crate) fn sample_name(sample: oadec_engine::api::WavSample) -> &'static str {
    match sample {
        oadec_engine::api::WavSample::Int24 => "s24le",
        oadec_engine::api::WavSample::Float32 => "f32le",
        oadec_engine::api::WavSample::Int32 => "s32le",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_of_an_output_are_numbered_before_its_extension() {
        let name = |s: &str, k| part_name(Path::new(s), k);
        assert_eq!(name("out.wav", 1), Path::new("out.wav"));
        assert_eq!(name("out.wav", 2), Path::new("out.002.wav"));
        assert_eq!(name("dir/out.pcm", 12), Path::new("dir/out.012.pcm"));
        assert_eq!(name("take.one.wav", 3), Path::new("take.one.003.wav"));
        assert_eq!(name("out", 2), Path::new("out.002"));
        assert_eq!(name("dir/out", 1000), Path::new("dir/out.1000"));
    }

    /// Two parts of a mono output, the second named so that it fails where
    /// `failing`.
    fn two_parts(dir: &Path, failing: bool) -> Parts {
        use oadec_engine::api::{WavSample, WavSpec};
        let spec = WavSpec {
            channels: 1,
            rate: 48_000,
            mask: 0,
            sample: WavSample::Int24,
        };
        let names = ["C".to_string()];
        let form = PcmForm::of(oadec_engine::output::Container::Wav);
        let mut parts = Parts::new(&dir.join("out.wav"), form, Default::default());
        parts.open(spec, &names, &[0x4], 0).unwrap();
        parts.write(&[1, 2, 3]).unwrap();
        if failing {
            // the parts after the first are named by it
            parts.name = dir.join("out.fails-to-write.wav");
        }
        parts.next(spec, &names, &[0x4], 0).unwrap();
        parts.write(&[4, 5, 6]).unwrap();
        parts
    }

    /// A new file that a program holds as the parts are taken back stays, and
    /// each is said: that of the part whose close failed, and the others'.
    #[cfg(windows)]
    #[test]
    fn r19_p1_the_new_files_of_parts_that_cannot_be_removed_are_said() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("oadec-parts-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut parts = two_parts(&dir, true);
        let held: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let mut options = std::fs::OpenOptions::new();
                let hold = options.read(true).share_mode(0x1 | 0x2).open(&path);
                (hold.unwrap(), path)
            })
            .collect();
        assert_eq!(held.len(), 2);
        assert!(parts.finish().is_err());
        parts.end_failed(false);
        let lines = parts.given_up();
        assert_eq!(lines.len(), 2, "{lines:?}");
        for (_, path) in &held {
            let name = path.display().to_string();
            let said = |l: &String| l.contains(&name) && l.contains("could not be taken back");
            assert!(lines.iter().any(said), "{lines:?}");
        }
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The parts take their names together once the last is whole. A decode
    /// that fails on its stream keeps every part as partial, closed with what
    /// it holds, and says so once; where a close fails, it is a failed write,
    /// and every part goes. A refusal leaves no part. The files that were
    /// there stay in all three.
    #[test]
    fn r19_p1_the_parts_of_a_decode_are_whole_or_partial_together() {
        let dir = std::env::temp_dir().join(format!("oadec-parts-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (failing, end, whole, kept) in [
            (false, "finish", true, false),
            (false, "stream", false, true),
            (true, "stream", false, false),
            (true, "finish", false, false),
            (false, "gone", false, false),
        ] {
            let second = if failing {
                "out.fails-to-write.002.wav"
            } else {
                "out.002.wav"
            };
            for old in ["out.wav", second] {
                std::fs::write(dir.join(old), b"old").unwrap();
            }
            let mut parts = two_parts(&dir, failing);
            let case = format!("failing {failing}, {end}");
            if end == "finish" {
                assert_eq!(parts.finish().is_ok(), whole, "{case}");
                if !whole {
                    parts.end_failed(false);
                }
            } else {
                parts.end_failed(end == "gone");
            }
            let lines = parts.given_up();
            assert!(parts.given_up().is_empty(), "{case}");
            let made = parts.made.clone();
            drop(parts);
            let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
            for old in ["out.wav", second] {
                assert_eq!(read(old) != b"old", whole, "{case}: {old}");
            }
            let partial = ["out.partial.wav", "out.002.partial.wav"];
            for name in partial {
                assert_eq!(dir.join(name).exists(), kept, "{case}: {name}");
            }
            if kept {
                assert_eq!(made, partial.map(|name| dir.join(name)), "{case}");
                assert_eq!(lines.len(), 2, "{case}: {lines:?}");
                let bytes = read(partial[1]);
                assert_eq!(bytes[bytes.len() - 8..bytes.len() - 4], 3u32.to_le_bytes());
            } else {
                assert!(lines.is_empty(), "{case}: {lines:?}");
            }
            for entry in std::fs::read_dir(&dir).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                assert!(!name.starts_with(".oadec-"), "{case}: {name}");
                std::fs::remove_file(dir.join(name)).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `clipped` has the samples always, the peak where there is one, and a
    /// gain only where something was clipped: silence has neither, and a
    /// decode that clipped nothing no gain.
    #[test]
    fn the_report_of_a_clip_says_null_where_there_is_nothing_to_say() {
        let said = |samples, peak| {
            clipped_json(&Clipping {
                samples,
                peak,
                bits: 24,
            })
        };
        assert_eq!(
            said(0, 0.0),
            json!({"samples": 0, "peak_dbfs": null, "gain_db": null})
        );
        let quiet = said(0, 0.5);
        assert_eq!(quiet["samples"], 0);
        assert!((quiet["peak_dbfs"].as_f64().unwrap() + 6.0206).abs() < 1e-3);
        assert!(quiet["gain_db"].is_null());
        assert_eq!(
            said(7, 2.0),
            json!({"samples": 7, "peak_dbfs": 20.0 * 2f64.log10(), "gain_db": -6.03})
        );
    }
}
