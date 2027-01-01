//! `oadec verify`: integrity counters over a whole stream.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context as _, Result};
use oadec_truehd::damage::{Region, RegionKind};
use oadec_truehd::decoder::MatrixBypassDifference;
use oadec_truehd::disc::{self, Disc, Row};
use oadec_truehd::{
    Location, MAX_PRESENTATIONS, MajorSync, Provenance, RuleId, Severity, StreamConfig, Tally, Unit,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::decode::{Order, Session};
use crate::source::{Reader, Source, Walk, Watcher};
use crate::{input, scan};

/// The lossless check words one presentation's decode evaluated.
#[derive(Debug, Clone, Serialize)]
pub struct PresentationChecks {
    pub presentation: usize,
    pub evaluated: u64,
    pub failed: u64,
    /// Checks not evaluated because their section spans a seamless branch.
    pub skipped: u64,
    /// The first problem the decoder described: a failed check, or a fault
    /// the integrity pass counts as well.
    pub first_problem: Option<String>,
    /// Why the decode stopped before the end of the stream, if it did.
    pub error: Option<String>,
    /// Access units whose samples needed more bits than `max_bits` allows,
    /// which `decode` counts against its verdict.
    pub max_bits_violations: u64,
    /// Samples beyond 24 bits, which every writer can only clamp and `decode`
    /// counts against its verdict.
    pub clipped: u64,
    /// Differences of the `0x31EC` matrix readings, by substream; the JSON
    /// report gives them once for the stream instead.
    #[serde(skip)]
    pub matrix_bypass_differences: [MatrixBypassDifference; MAX_PRESENTATIONS],
}

#[derive(Serialize)]
struct SubstreamMatrixBypassDifference {
    substream: usize,
    outputs: u64,
    first_au: u64,
}

/// What `verify --decode` adds to the integrity pass.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LosslessChecks {
    pub evaluated: u64,
    pub failed: u64,
    pub skipped: u64,
    pub per_presentation: Vec<PresentationChecks>,
}

impl LosslessChecks {
    fn matrix_bypass_differences(
        &self,
    ) -> impl Iterator<Item = SubstreamMatrixBypassDifference> + '_ {
        self.per_presentation.iter().flat_map(|p| {
            p.matrix_bypass_differences
                .iter()
                .enumerate()
                .filter(|(_, difference)| difference.outputs != 0)
                .map(|(substream, difference)| SubstreamMatrixBypassDifference {
                    substream,
                    outputs: difference.outputs,
                    first_au: difference.first_au,
                })
        })
    }

    /// Whether every check held and every presentation decoded to the end.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.failed == 0
            && self
                .per_presentation
                .iter()
                .all(|p| p.error.is_none() && p.max_bits_violations == 0 && p.clipped == 0)
    }
}

/// Access units handed to the decodes of the presentations at a time: enough
/// of them that handing them over costs nothing beside decoding them.
const UNITS_AT_A_TIME: usize = 64;

/// How many times that many units a decode may have waiting for it before
/// the reader of the stream waits for the decode.
const WAITING: usize = 2;

/// Decodes every presentation the stream carries and collects the lossless
/// check words the decoder evaluated.
///
/// The integrity pass parses every segment and checks its parity and CRC, but
/// it makes no samples, so the check word a restart header carries over the
/// decoded output of the section before it was never evaluated by `verify` --
/// only by a decode, and only for the one presentation that decode asked for.
/// A presentation that is a copy of another is not decoded twice: its samples,
/// and so its checks, are those of the other.
///
/// The stream is read once, on the thread that calls, and every presentation
/// is decoded on a thread of its own from the units all of them are handed:
/// the whole takes as long as the widest presentation and not as long as all
/// of them.
fn lossless_checks(source: &Source, ms: &MajorSync) -> Result<LosslessChecks> {
    let said = std::thread::scope(|scope| -> Result<Vec<PresentationChecks>> {
        let mut hand = hand_over(scope, ms)?;
        let read = input::for_each_unit(source, |unit| {
            hand.take(unit);
            Ok(())
        });
        let said = hand.end();
        read.map(|_| said)
    })?;
    Ok(summed(said))
}

/// Begins a decode, on a thread of its own, of every presentation a stream
/// whose first major sync is `ms` carries itself: what the units are to be
/// handed to.
fn hand_over<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    ms: &MajorSync,
) -> Result<HandOver<'scope>> {
    let config = StreamConfig::from_major_sync(ms)?;
    let carried: Vec<usize> = (0..MAX_PRESENTATIONS)
        .filter(|&p| config.presentations.is_carried(p))
        .collect();
    let per_presentation = carried.into_iter().map(|presentation| {
        let (to, units) = std::sync::mpsc::sync_channel::<Arc<Vec<Unit>>>(WAITING);
        (
            to,
            scope.spawn(move || presentation_checks(presentation, &units)),
        )
    });
    let (to, decodes) = per_presentation.unzip();
    Ok(HandOver {
        to,
        decodes,
        units: Vec::with_capacity(UNITS_AT_A_TIME),
    })
}

/// The checks of every presentation, added up.
fn summed(per_presentation: Vec<PresentationChecks>) -> LosslessChecks {
    let mut checks = LosslessChecks::default();
    for p in per_presentation {
        checks.evaluated += p.evaluated;
        checks.failed += p.failed;
        checks.skipped += p.skipped;
        checks.per_presentation.push(p);
    }
    checks
}

/// What hands the units of a stream to the decodes of its presentations,
/// each on a thread of its own, [`UNITS_AT_A_TIME`] at a time.
struct HandOver<'scope> {
    to: Vec<std::sync::mpsc::SyncSender<Arc<Vec<Unit>>>>,
    decodes: Vec<std::thread::ScopedJoinHandle<'scope, PresentationChecks>>,
    units: Vec<Unit>,
}

impl HandOver<'_> {
    /// The next unit.
    fn take(&mut self, unit: Unit) {
        self.units.push(unit);
        if self.units.len() == UNITS_AT_A_TIME {
            let units = std::mem::replace(&mut self.units, Vec::with_capacity(UNITS_AT_A_TIME));
            self.give(units);
        }
    }

    fn give(&self, units: Vec<Unit>) {
        let give = |units: Vec<Unit>| {
            let units = Arc::new(units);
            for to in &self.to {
                // a decode that has stopped at a fault takes no more of
                // them, and that is no fault of the hand-over
                let _ = to.send(Arc::clone(&units));
            }
        };
        give(units);
    }

    /// The stream has ended: what each decode said, in the order of the
    /// presentations.
    fn end(mut self) -> Vec<PresentationChecks> {
        let units = std::mem::take(&mut self.units);
        let give = |units| self.give(units);
        // the units after the last full hand-over
        give(units);
        // the decodes end when there is nothing more to hand them
        drop(self.to);
        self.decodes
            .into_iter()
            .map(|decode| {
                decode
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    }
}

/// The scan of `verify --decode` and the decodes of the presentations beside
/// it, lent the units of a pass over a stream read once: what
/// [`scan_beside_the_decodes`] does with a stream it reads twice.
///
/// The decodes begin at the unit at which the scan has the first major sync,
/// as they begin once it is told there. They are handed every unit from the
/// first: a decode that opens at a unit without a major sync, or one that
/// does not parse, stops there with its error and takes nothing more
/// ([`Session::decode`]), and the scan has the first major sync at the first
/// unit when that unit has one that parses. So the first unit is the one
/// held until the decodes begin, and no other: the units between it and the
/// one that carries the first major sync are units no decode takes.
struct Beside<'scope, 'env> {
    scope: &'scope std::thread::Scope<'scope, 'env>,
    scanning: scan::Scanning,
    /// The first unit, while no decode has begun.
    first: Option<Unit>,
    hand: Option<HandOver<'scope>>,
    /// The decodes could not begin.
    refused: Option<anyhow::Error>,
}

impl crate::pipeline::Stage for Beside<'_, '_> {
    fn unit(&mut self, lent: &crate::pipeline::UnitRef<'_>) -> Result<()> {
        let Some(unit) = lent.truehd() else {
            return Ok(());
        };
        self.scanning.take(unit);
        if let Some(hand) = &mut self.hand {
            hand.take(unit.clone());
            return Ok(());
        }
        if self.refused.is_some() {
            return Ok(());
        }
        let Some(sync) = &self.scanning.scan.first_major_sync else {
            if lent.index == 0 {
                self.first = Some(unit.clone());
            }
            return Ok(());
        };
        match hand_over(self.scope, sync) {
            Ok(mut hand) => {
                if let Some(first) = self.first.take() {
                    hand.take(first);
                }
                hand.take(unit.clone());
                self.hand = Some(hand);
            }
            Err(e) => self.refused = Some(e),
        }
        Ok(())
    }

    fn finish(&mut self, end: &crate::pipeline::PassEnd) -> Result<()> {
        self.scanning.finish(end)
    }
}

/// The scan and the decodes of `verify --decode` of a stream read once, as
/// [`scan_beside_the_decodes`] gives them.
fn scan_and_decodes_from<R: std::io::Read>(
    name: &str,
    input: crate::pipeline::Once<R>,
    watcher: Option<&Arc<dyn crate::source::Watcher>>,
    opts: &Options,
) -> Result<(Box<scan::Scan>, Option<Result<LosslessChecks>>)> {
    std::thread::scope(|scope| {
        let mut beside = Beside {
            scope,
            scanning: scan::Scanning::new(name, opts.max_per_rule, opts.trace_fifo.is_some()),
            first: None,
            hand: None,
            refused: None,
        };
        let read = crate::pipeline::Pass::run(input, name, watcher, &mut [&mut beside]);
        let Beside {
            scanning,
            hand,
            refused,
            ..
        } = beside;
        // the decodes are joined however the pass ended
        let checks = match (hand, refused) {
            (Some(hand), _) => Some(Ok(summed(hand.end()))),
            (None, Some(e)) => Some(Err(e)),
            (None, None) => None,
        };
        read?;
        Ok((scanning.scan, checks))
    })
}

/// The checks of `verify` beside the pass of another command over a stream
/// read once: what [`spawn_stream_check`] runs on a thread of its own over a
/// stream it reads again.
#[derive(Debug)]
pub(crate) enum Checking {
    /// Of a TrueHD stream.
    TrueHd(scan::Scanning),
    /// Of an AC-3 family stream.
    Ac3(Box<crate::eac3::Checking>),
}

impl Checking {
    /// The checks of a stream of `codec`, which reports call `name`.
    pub(crate) fn new(name: &str, codec: crate::pipeline::Codec) -> Self {
        match codec {
            crate::pipeline::Codec::TrueHd => Self::TrueHd(scan::Scanning::new(
                name,
                Tally::DEFAULT_MAX_PER_RULE,
                false,
            )),
            crate::pipeline::Codec::Ac3 => Self::Ac3(Box::new(crate::eac3::Checking::new())),
        }
    }

    /// The verdict, as [`join_stream_check`] gives it.
    pub(crate) fn verdict(self) -> Result<StreamCheck> {
        self.timing_verdict(false).map(|(verdict, _)| verdict)
    }

    fn timing_verdict(self, followed: bool) -> Result<TimingVerdict> {
        match self {
            Self::TrueHd(scanning) => {
                let warnings = TimingWarnings::from_tally(&scanning.scan.diag.tally);
                Ok((truehd_check_of(*scanning.scan, followed), warnings))
            }
            Self::Ac3(checking) => Ok((checking.verdict()?, TimingWarnings::default())),
        }
    }
}

impl crate::pipeline::Stage for Checking {
    fn unit(&mut self, unit: &crate::pipeline::UnitRef<'_>) -> Result<()> {
        match self {
            Self::TrueHd(s) => s.unit(unit),
            Self::Ac3(c) => c.unit(unit),
        }
    }

    fn gap(&mut self, gap: &crate::pipeline::Ac3Gap) {
        match self {
            Self::TrueHd(s) => s.gap(gap),
            Self::Ac3(c) => c.gap(gap),
        }
    }

    fn finish(&mut self, end: &crate::pipeline::PassEnd) -> Result<()> {
        match self {
            Self::TrueHd(s) => s.finish(end),
            Self::Ac3(c) => c.finish(end),
        }
    }
}

/// Decodes one presentation from the units it is handed, and says what its
/// lossless checks came to. A decode that stops at a fault takes no more
/// units: the others go on without it.
fn presentation_checks(
    presentation: usize,
    units: &std::sync::mpsc::Receiver<Arc<Vec<Unit>>>,
) -> PresentationChecks {
    let mut session = Session::new(presentation, false, Order::Stream);
    let mut error = None;
    let mut clipped = 0u64;
    'stream: for handed in units {
        for unit in handed.iter() {
            // no start is asked for here, so a session has nothing to remark
            match session.decode(unit, &mut std::io::sink()) {
                // counted with the rule every writer clamps by, so the count
                // is the one `decode` reports for the same presentation
                Ok(Some(frame)) => {
                    for row in frame.pcm {
                        for &ch in frame.order {
                            clipped += u64::from(oadec_spatial::clamp_i24(row[ch]).1);
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    error = Some(format!("{e:#}"));
                    break 'stream;
                }
            }
        }
    }
    match session.stats() {
        Some(s) => PresentationChecks {
            presentation,
            evaluated: s.lossless_checks,
            failed: s.lossless_mismatches,
            skipped: s.lossless_checks_skipped,
            first_problem: s.first_problem.clone(),
            error,
            max_bits_violations: s.max_bits_violations,
            clipped,
            matrix_bypass_differences: s.matrix_bypass_differences,
        },
        None => PresentationChecks {
            presentation,
            evaluated: 0,
            failed: 0,
            skipped: 0,
            first_problem: None,
            error,
            max_bits_violations: 0,
            clipped,
            matrix_bypass_differences: Default::default(),
        },
    }
}

/// The scan of `verify --decode` and, beside it, the decodes of the
/// presentations: the scan on a thread of its own, the decodes begun from
/// this one as soon as the scan has the major sync they are configured from.
/// The second of the pair is `None` for a stream in which the scan found no
/// major sync, and the error of the decodes where they could not go on.
///
/// The stream is read twice, as it was when one followed the other, and the
/// two readers are the scan and what hands the units to the decodes. This
/// thread is the one that draws how far the command has got, and what it
/// draws is the slower of the two. Where the scan fails, the error is the
/// one it failed with, as it was when the scan came first: it is an error of
/// reading the stream, which the other reader does not get past either.
fn scan_beside_the_decodes(
    source: &Source,
    opts: &Options,
) -> Result<(Box<scan::Scan>, Option<Result<LosslessChecks>>)> {
    std::thread::scope(|scope| {
        let (tell, told) = std::sync::mpsc::channel::<MajorSync>();
        let scanning = scope.spawn(move || {
            scan::scan_announcing(
                source,
                opts.max_per_rule,
                opts.trace_fifo.is_some(),
                &|| true,
                &|sync| {
                    let _ = tell.send(sync.clone());
                },
            )
            // A scan is large. It goes onto the heap here, on the thread that
            // made it: handed back by value it stood on the stack of the
            // thread that waits for it once for every function it passed
            // through, which a build without optimisation does not have room
            // for.
            .map(Box::new)
        });
        // told once, or not at all when the scan ends without a major sync
        let checks = told.recv().ok().map(|sync| lossless_checks(source, &sync));
        let scan = scanning
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        Ok((scan, checks))
    })
}

/// What `verify` concludes about a stream, for the commands that report its
/// metadata.
///
/// `docs/exit-codes.md` has every command that delivers metadata decide with
/// the faults `verify` counts. `emdf` and `oamd` walk only what they report, and
/// each time they re-derived the verdict from that walk a fault it does not read
/// was missed: a byte skipped, a failed CRC, a JOC payload, the audio of a
/// substream. They take this verdict from the same checks instead.
#[derive(Debug, Clone, Serialize)]
pub struct StreamCheck {
    /// Whether `verify` would call the stream clean.
    pub clean: bool,
    /// The first problem `verify` names.
    pub first_problem: Option<String>,
}

pub(crate) fn visit_diagnostics<R: oadec_diag::Rule>(
    tally: &oadec_diag::Tally<R>,
    mut visit: impl FnMut(&str, Severity, &str),
) {
    for (rule, findings) in tally.iter() {
        let info = rule.info();
        for finding in &findings.listed {
            visit(info.id, info.severity, &finding.message);
        }
    }
}

/// The rules of `tally` with findings counted and not listed.
pub(crate) fn visit_unlisted<R: oadec_diag::Rule>(
    tally: &oadec_diag::Tally<R>,
    mut visit: impl FnMut(&'static str, u64),
) {
    for (rule, findings) in tally.iter() {
        if findings.suppressed() > 0 {
            visit(rule.info().id, findings.suppressed());
        }
    }
}

#[derive(Debug)]
pub(crate) struct DeliveryCheck {
    pub(crate) verdict: StreamCheck,
    pub(crate) timing_warnings: TimingWarnings,
    diagnostics: Vec<(String, Severity, String)>,
    unlisted: Vec<(&'static str, u64)>,
}

impl DeliveryCheck {
    pub(crate) fn new<R: oadec_diag::Rule>(
        source: &Source,
        tally: &oadec_diag::Tally<R>,
        verdict: StreamCheck,
    ) -> Self {
        let mut diagnostics = Vec::new();
        let mut unlisted = Vec::new();
        if source.diagnostic_watcher().is_some() {
            visit_diagnostics(tally, |kind, severity, message| {
                diagnostics.push((kind.to_owned(), severity, message.to_owned()));
            });
            visit_unlisted(tally, |kind, count| unlisted.push((kind, count)));
        }
        Self {
            verdict,
            timing_warnings: TimingWarnings::default(),
            diagnostics,
            unlisted,
        }
    }

    pub(crate) fn say(&self, source: &Source, member: Option<u8>) {
        if let Some(watcher) = source.diagnostic_watcher() {
            for (kind, severity, message) in &self.diagnostics {
                watcher.diagnostic(kind, *severity, message, member);
            }
            for (kind, count) in &self.unlisted {
                watcher.unlisted(kind, *count, member);
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct TimingWarnings([u64; 2]);

impl TimingWarnings {
    const RULES: [RuleId; 2] = [RuleId::TimingSameRateJump, RuleId::TimingMissedOutput];

    pub(crate) fn from_tally(tally: &Tally) -> Self {
        Self(Self::RULES.map(|rule| tally.get(rule).map_or(0, |t| t.count)))
    }

    pub(crate) fn entries(self) -> impl Iterator<Item = (&'static str, u64)> {
        Self::RULES
            .into_iter()
            .zip(self.0)
            .filter(|&(_, count)| count != 0)
            .map(|(rule, count)| (rule.info().id, count))
    }
}

/// Checks a delivery over a stream of either codec.
fn delivery_check(
    source: &Source,
    followed: bool,
    go_on: &dyn Fn() -> bool,
) -> Result<DeliveryCheck> {
    if crate::eac3::is_eac3(source)? {
        return crate::eac3::delivery_check(source, go_on);
    }
    let scan = scan::scan_while(source, Tally::DEFAULT_MAX_PER_RULE, false, go_on)?;
    let verdict = truehd_check_of_ref(&scan, followed);
    let mut check = DeliveryCheck::new(source, &scan.diag.tally, verdict);
    check.timing_warnings = TimingWarnings::from_tally(&scan.diag.tally);
    Ok(check)
}

/// The checks of a delivery that followed the changes of
/// configuration: a change the stream signals at a major sync and the
/// delivery followed is not a fault of what it delivered, so
/// `config.changed` is left out of the verdict; every other rule is in it.
pub(crate) fn truehd_check_of(scan: scan::Scan, followed: bool) -> StreamCheck {
    truehd_check_of_ref(&scan, followed)
}

fn truehd_check_of_ref(scan: &scan::Scan, followed: bool) -> StreamCheck {
    let counts = |rule: RuleId| !(followed && rule == RuleId::ConfigChanged);
    let clean = if followed {
        !scan
            .diag
            .tally
            .iter()
            .any(|(r, _)| counts(r) && r.info().severity >= Severity::Error)
    } else {
        // the default verdict of `verify`: every counter it has always read,
        // and the rules without a counter that fail a stream by default
        scan.diag.tally.passes(Severity::Error)
    };
    let first_error = if followed
        && scan
            .diag
            .tally
            .get(RuleId::ConfigChanged)
            .is_some_and(|t| scan.first_error.as_deref() == Some(t.first.message.as_str()))
    {
        None
    } else {
        scan.first_error.clone()
    };
    StreamCheck {
        clean: scan.first_major_sync.is_some() && clean,
        first_problem: first_error.or_else(|| {
            scan.diag
                .tally
                .iter()
                .find(|(r, _)| counts(*r) && r.info().severity >= Severity::Error)
                .map(|(r, t)| format!("{}: {}", r.info().id, t.first.message))
        }),
    }
}

/// The checks of `verify` of a TrueHD stream read once, on a thread of their
/// own. A file is read twice, the checks in a pass of their own
/// ([`spawn_stream_check`]); a pipe can be read once, and is read once: the
/// pass that decodes it reads through a [`Tee`], which hands the bytes it
/// reads to the thread, and the thread frames them and runs [`Checking`]
/// over the units in a pass of its own, as it would over a file. So the
/// decode is not held to the checks, and the two threads share the work as
/// they do over a file.
///
/// Until round 11 the pass lent every access unit to the thread one by one,
/// a copy of it on a channel: the two threads spent more time waking each
/// other than checking: a render of a TrueHD stream from a pipe took about
/// 14% more wall time than 0.13.0's, which took the pipe into memory whole,
/// and the thread of the checks nearly three times the processor time.
pub(crate) struct CheckingThread {
    thread: Option<std::thread::JoinHandle<Result<TimingVerdict>>>,
}

pub(crate) type TimingVerdict = (StreamCheck, TimingWarnings);

/// What a [`Tee`] hands the thread of its checks.
enum Piece {
    /// The next bytes of the stream.
    Bytes(Vec<u8>),
    /// The stream has ended: the reader of the pass read to its end.
    End,
}

/// Bytes a [`Tee`] holds before it hands them on.
const TEE_PIECE: usize = 256 << 10;

/// Pieces in flight between a pass and the thread of its checks: with
/// [`TEE_PIECE`], four megabytes at most, whatever the length of the stream.
const TEE_QUEUE: usize = 16;

/// What the checks are told where the pass stopped before the stream ended.
const PASS_STOPPED: &str = "the pass ended before the stream did";

impl CheckingThread {
    /// The checks of a TrueHD stream that reports call `name`, started over
    /// what is read through the [`Tee`] of `from` handed back, for a
    /// delivery that follows the changes of configuration where `followed`
    /// ([`truehd_check_of`]). The checks read what the tee reads, from its
    /// first byte to the end it reads; a tee dropped before that ends them
    /// on an error.
    pub(crate) fn tee<R: io::Read>(from: R, name: &str, followed: bool) -> (Tee<R>, Self) {
        let (to, pieces) = std::sync::mpsc::sync_channel::<Piece>(TEE_QUEUE);
        let name = name.to_string();
        let thread = std::thread::spawn(move || {
            let input = crate::pipeline::Once::new(Handed {
                pieces,
                piece: Vec::new(),
                at: 0,
                ended: false,
            })
            .map_err(|e| crate::pipeline::read_error(&name, e))?
            .framed_as(crate::pipeline::Codec::TrueHd);
            let mut checking = Checking::new(&name, crate::pipeline::Codec::TrueHd);
            crate::pipeline::Pass::run(input, &name, None, &mut [&mut checking])?;
            checking.timing_verdict(followed)
        });
        let tee = Tee {
            from,
            to: Some(to),
            piece: Vec::with_capacity(TEE_PIECE),
        };
        (
            tee,
            Self {
                thread: Some(thread),
            },
        )
    }

    /// The verdict, once the pass has read the stream to its end through
    /// the tee and dropped it.
    pub(crate) fn timing_verdict(mut self) -> Result<TimingVerdict> {
        self.thread
            .take()
            .expect("the thread is there until it is joined")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

impl Drop for CheckingThread {
    fn drop(&mut self) {
        // the pass failed, and its tee was dropped with it: the channel
        // closing ends the thread
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A reader of the stream of a pass that hands what it reads to the thread
/// of the checks ([`CheckingThread::tee`]), [`TEE_PIECE`] bytes at a time,
/// and tells it the end once it reads it.
pub(crate) struct Tee<R> {
    from: R,
    /// To the thread of the checks, until the end was told or the thread
    /// stopped.
    to: Option<std::sync::mpsc::SyncSender<Piece>>,
    /// What was read and not handed on yet.
    piece: Vec<u8>,
}

impl<R> Tee<R> {
    /// Hands the thread `piece`; a thread that has stopped has its error to
    /// give at the verdict, and is handed nothing more.
    fn hand(&mut self, piece: Piece) {
        if let Some(to) = &self.to
            && to.send(piece).is_err()
        {
            self.to = None;
        }
    }
}

impl<R: io::Read> io::Read for Tee<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buf)?;
        if self.to.is_none() {
            return Ok(n);
        }
        if n == 0 {
            let piece = std::mem::take(&mut self.piece);
            if !piece.is_empty() {
                self.hand(Piece::Bytes(piece));
            }
            self.hand(Piece::End);
            self.to = None;
        } else {
            // a read of a pipe can be four megabytes: it goes on in pieces,
            // so what waits for the thread is bounded by the pieces alone
            let mut rest = &buf[..n];
            while !rest.is_empty() {
                let take = (TEE_PIECE - self.piece.len()).min(rest.len());
                self.piece.extend_from_slice(&rest[..take]);
                rest = &rest[take..];
                if self.piece.len() == TEE_PIECE {
                    let piece = std::mem::replace(&mut self.piece, Vec::with_capacity(TEE_PIECE));
                    self.hand(Piece::Bytes(piece));
                }
            }
        }
        Ok(n)
    }
}

/// The stream as the thread of the checks is handed it by a [`Tee`].
struct Handed {
    pieces: std::sync::mpsc::Receiver<Piece>,
    piece: Vec<u8>,
    /// What of `piece` was read.
    at: usize,
    /// The end was told.
    ended: bool,
}

impl io::Read for Handed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.piece.len() {
            if self.ended {
                return Ok(0);
            }
            match self.pieces.recv() {
                Ok(Piece::Bytes(piece)) => (self.piece, self.at) = (piece, 0),
                Ok(Piece::End) => self.ended = true,
                Err(_) => return Err(io::Error::other(PASS_STOPPED)),
            }
        }
        let n = (self.piece.len() - self.at).min(buf.len());
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// The checks of `verify` going over a stream on a thread of their own, for a
/// command that reads the same stream in a pass of its own meanwhile.
///
/// The thread does not outlive this value. A command that ends early on an
/// error of its own drops it, and the check is then told to stop, which it
/// does at its next access unit or syncframe, and is waited for. Until this
/// held the thread it was left to run on behind a command that had returned,
/// which ended with the process and so was harmless only in a process.
#[derive(Debug)]
pub struct StreamChecking {
    thread: Option<std::thread::JoinHandle<Result<DeliveryCheck>>>,
    given_up: Arc<AtomicBool>,
}

/// Starts the checks of `verify` on a thread of their own.
pub fn spawn_stream_check(source: &Source) -> StreamChecking {
    spawn_under(source, Arc::new(AtomicBool::new(false)), false)
}

/// [`spawn_stream_check`] for a delivery that follows the changes of
/// configuration of a TrueHD stream where `followed` ([`truehd_check_of`]).
/// The stream is opened before this returns, and once: the checks read the
/// file that has the name now, whatever becomes of the name.
///
/// # Errors
/// What opening the source gives, and reading its head.
pub(crate) fn spawn_stream_check_of(source: &Source, followed: bool) -> Result<StreamChecking> {
    let source = opened(source)?;
    Ok(spawn_under(
        &source,
        Arc::new(AtomicBool::new(false)),
        followed,
    ))
}

/// The stream of `source`, opened here ([`read_by`]).
fn opened(source: &Source) -> Result<Source> {
    let reader = source
        .open()
        .with_context(|| format!("opening {}", source.name()))?;
    read_by(source, reader)
}

/// The stream of `source` as `reader` gives it, for one walk over it that
/// tells the watcher what a walk over `source` tells it.
fn read_by(source: &Source, reader: Reader) -> Result<Source> {
    let total = match &reader {
        Reader::File(file) => file.metadata().map(|m| m.len()),
        _ => source.size(),
    };
    let total = total.unwrap_or(0);
    let once = Source::once(source.name(), reader)
        .with_context(|| format!("reading {}", source.name()))?;
    Ok(match source.watcher() {
        Some(watcher) => once.watched(Arc::new(Measured {
            watcher: Arc::clone(watcher),
            total,
        })),
        None => once,
    })
}

/// The watcher of a file read through [`Source::once`]: a walk over that has
/// no total, and is told the size of the file here.
#[derive(Debug)]
struct Measured {
    watcher: Arc<dyn Watcher>,
    total: u64,
}

impl Watcher for Measured {
    fn begin(&self, what: &'static str, _total: u64) -> Box<dyn Walk> {
        self.watcher.begin(what, self.total)
    }

    // the checks keep what they find, and the delivery says it
    fn wants_diagnostics(&self) -> bool {
        self.watcher.wants_diagnostics()
    }
}

/// Starts the checks on a thread that gives the stream up once `given_up`
/// is set.
fn spawn_under(source: &Source, given_up: Arc<AtomicBool>, followed: bool) -> StreamChecking {
    let source = source.clone();
    let flag = Arc::clone(&given_up);
    StreamChecking {
        thread: Some(std::thread::spawn(move || {
            let go_on = || !flag.load(Ordering::Relaxed);
            delivery_check(&source, followed, &go_on)
        })),
        given_up,
    }
}

/// The verdict of a check started with [`spawn_stream_check`].
pub fn join_stream_check(check: StreamChecking) -> Result<StreamCheck> {
    join_delivery_check(check).map(|check| check.verdict)
}

pub(crate) fn join_delivery_check(mut check: StreamChecking) -> Result<DeliveryCheck> {
    let thread = check
        .thread
        .take()
        .expect("the thread is there until it is joined");
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

impl Drop for StreamChecking {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.given_up.store(true, Ordering::Relaxed);
            // Nobody is left to hear its verdict, or a panic of its own:
            // the command is already on its way out with an error.
            let _ = thread.join();
        }
    }
}

/// How `verify` judges a TrueHD stream and how much of what it found it lists.
#[derive(Debug, Clone)]
pub struct Options {
    /// Decode every presentation and evaluate the lossless check words.
    pub decode: bool,
    /// The lightest severity that fails the run.
    pub fail_on: Severity,
    /// Findings listed in full per rule (0 lists every one); counts are
    /// never limited.
    pub max_per_rule: usize,
    /// Where to write the decoder-buffer trace, one row per access unit.
    pub trace_fifo: Option<std::path::PathBuf>,
    /// Disc formats the stream must fit for the run to pass.
    pub require_disc: Vec<Disc>,
    /// Also report the census: how often each element of the syntax occurs.
    pub census: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            decode: false,
            fail_on: Severity::Error,
            max_per_rule: Tally::DEFAULT_MAX_PER_RULE,
            trace_fifo: None,
            require_disc: Vec::new(),
            census: false,
        }
    }
}

/// The substreams the stream declares, which are the ones a census is of.
fn carried_substreams(scan: &scan::Scan) -> usize {
    scan.config
        .as_ref()
        .map_or(0, |c| usize::from(c.substreams).min(4))
}

/// Writes what every unit puts into the decoder buffer as CSV.
fn write_trace(path: &Path, layouts: &[oadec_truehd::buffer::UnitLayout]) -> Result<()> {
    use std::io::Write as _;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(
        w,
        "unit,offset,bytes,input_timing,major_sync,dir0,dir1,dir2,dir3,ss0,ss1,ss2,ss3,extra,out0,out1,out2,out3"
    )?;
    for l in layouts {
        let ot = |i: usize| l.output_timing[i].map_or_else(String::new, |v| v.to_string());
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            l.index,
            l.offset,
            l.len_bytes,
            l.input_timing,
            l.major_sync_bytes,
            l.directory_bytes[0],
            l.directory_bytes[1],
            l.directory_bytes[2],
            l.directory_bytes[3],
            l.substream_bytes[0],
            l.substream_bytes[1],
            l.substream_bytes[2],
            l.substream_bytes[3],
            l.extra_bytes,
            ot(0),
            ot(1),
            ot(2),
            ot(3)
        )?;
    }
    w.flush()?;
    Ok(())
}

/// Records what the decodes of `verify --decode` found as findings.
fn record_lossless(diag: &mut Tally, checks: &LosslessChecks) {
    for p in &checks.per_presentation {
        if p.failed > 0 {
            diag.add(
                RuleId::DecodeLosslessCheck,
                Location::default(),
                p.failed,
                || {
                    format!(
                        "presentation {}: {} of {} check words failed; first: {}",
                        p.presentation,
                        p.failed,
                        p.evaluated,
                        p.first_problem.as_deref().unwrap_or("-")
                    )
                },
            );
        }
        if let Some(e) = &p.error {
            diag.add(RuleId::DecodeStopped, Location::default(), 1, || {
                format!("presentation {}: {e}", p.presentation)
            });
        }
        if p.max_bits_violations > 0 {
            diag.add(
                RuleId::DecodeMaxBits,
                Location::default(),
                p.max_bits_violations,
                || {
                    format!(
                        "presentation {}: {} access units need more bits than max_bits",
                        p.presentation, p.max_bits_violations
                    )
                },
            );
        }
        if p.clipped > 0 {
            diag.add(
                RuleId::DecodeClipped,
                Location::default(),
                p.clipped,
                || {
                    format!(
                        "presentation {}: {} samples beyond 24 bits",
                        p.presentation, p.clipped
                    )
                },
            );
        }
    }
}

/// `h:mm:ss.mmm` of a sample position.
pub(crate) fn clock(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as u64;
    format!(
        "{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// The time at the start of access unit `unit`, by the nominal count of
/// samples per unit (a gap or a branch is not accounted for).
fn seconds_at(scan: &scan::Scan, unit: u64) -> Option<f64> {
    let cfg = scan.config.as_ref()?;
    Some(unit as f64 * f64::from(cfg.samples_per_au) / f64::from(cfg.sampling_frequency))
}

/// A location as text: `au 101 @0x1A2B4+3 ss1 0:00:02.104`.
fn location_text(scan: &scan::Scan, at: &Location) -> String {
    let mut parts = Vec::new();
    if let Some(u) = at.unit {
        parts.push(format!("au {u}"));
    }
    if let Some(o) = at.offset {
        parts.push(match at.bit {
            Some(b) => format!("@0x{o:X}+{b}"),
            None => format!("@0x{o:X}"),
        });
    }
    if let Some(ss) = at.substream {
        parts.push(format!("ss{ss}"));
    }
    if let Some(t) = at.unit.and_then(|u| seconds_at(scan, u)) {
        parts.push(clock(t));
    }
    if parts.is_empty() {
        "--".to_string()
    } else {
        parts.join(" ")
    }
}

fn location_json(scan: &scan::Scan, at: &Location) -> Value {
    json!({
        "unit": at.unit,
        "offset": at.offset,
        "bit": at.bit,
        "substream": at.substream,
        "seconds": at.unit.and_then(|u| seconds_at(scan, u)),
    })
}

/// The `buffer` object of `verify --json`: the decoder-buffer model's peaks.
fn buffer_json(scan: &scan::Scan) -> Value {
    let (Some(m), Some(cfg)) = (&scan.fifo, &scan.config) else {
        return Value::Null;
    };
    let fs = f64::from(cfg.sampling_frequency);
    let substreams = usize::from(cfg.substreams).min(4);
    json!({
        "model": "docs/truehd.md, Decoder buffer",
        "max_latency": {
            "samples": m.max_latency.value,
            "ms": m.max_latency.value as f64 * 1000.0 / fs,
            "unit": m.max_latency.unit,
        },
        "min_latency": m.min_latency.map(|(v, u)| json!({"samples": v, "unit": u})),
        "max_data_rate": {"bps": m.max_rate.value, "unit": m.max_rate.unit},
        "substreams": (0..substreams).map(|s| json!({
            "depth": m.depth[s].value,
            "unit": m.depth[s].unit,
            "allowed": m.allowed(s),
        })).collect::<Vec<_>>(),
        "decoders": (0..4).filter(|&p| m.decoder_mask(p) != 0).map(|p| json!({
            "presentation": p,
            "substream_mask": m.decoder_mask(p),
            "depth": m.depth[4 + p].value,
            "unit": m.depth[4 + p].unit,
        })).collect::<Vec<_>>(),
        "whole_stream": {
            "depth": m.depth[8].value,
            "unit": m.depth[8].unit,
            "buffer_every_decoder_has": oadec_truehd::buffer::MIN_FIFO_BYTES,
        },
        "restarts": m.restarts,
    })
}

/// The `Buffer:` lines of the text report.
fn print_buffer(scan: &scan::Scan, out: &mut dyn Write) -> io::Result<()> {
    let (Some(m), Some(cfg)) = (&scan.fifo, &scan.config) else {
        return Ok(());
    };
    let fs = f64::from(cfg.sampling_frequency);
    writeln!(
        out,
        "Buffer:            delay up to {} samples ({:.1} ms, au {}); delivery up to {:.3} Mbit/s (au {})",
        m.max_latency.value,
        m.max_latency.value as f64 * 1000.0 / fs,
        m.max_latency.unit,
        m.max_rate.value as f64 / 1e6,
        m.max_rate.unit
    )?;
    let substreams = usize::from(cfg.substreams).min(4);
    let depths = (0..substreams)
        .map(|s| format!("{}/{}", m.depth[s].value, m.allowed(s)))
        .collect::<Vec<_>>()
        .join(", ");
    let decoders = (0..4)
        .filter(|&p| m.decoder_mask(p) != 0)
        .map(|p| format!("p{p} {}", m.depth[4 + p].value))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        out,
        "                   substream depth {depths} bytes; decoders {decoders}; stream {}/{} bytes",
        m.depth[8].value,
        oadec_truehd::buffer::MIN_FIFO_BYTES
    )?;
    Ok(())
}

/// The rules whose findings say a stream is delivered outside the bounds of
/// any TrueHD stream, which keep it off a film disc.
const DELIVERY_RULES: [RuleId; 6] = [
    RuleId::BufferSubstreamDepth,
    RuleId::BufferStreamDepth,
    RuleId::BufferLatencyOver75ms,
    RuleId::BufferLatencyUnderFrame,
    RuleId::RateOverDeclaredPeak,
    RuleId::RateOverCeiling,
];

/// How the stream fits each disc format, from its first major sync and the
/// delivery findings of the scan.
fn disc_rows(scan: &scan::Scan) -> Option<[Row; 3]> {
    let ms = scan.first_major_sync.as_ref()?;
    let mut facts = disc::Facts::from_major_sync(ms);
    facts.peak_delivery_bps = scan.fifo.as_ref().map_or(0, |m| m.max_rate.value);
    facts.delivery = DELIVERY_RULES
        .iter()
        .filter_map(|r| scan.diag.tally.get(*r).map(|t| (r.info().id, t.count)))
        .collect();
    Some(disc::judge(&facts))
}

/// The `disc` object of `verify --json`.
fn disc_json(rows: Option<&[Row; 3]>, required: &[Disc]) -> Value {
    let Some(rows) = rows else {
        return Value::Null;
    };
    json!({
        "model": "docs/truehd.md, Disc formats",
        "required": required.iter().map(|d| d.id()).collect::<Vec<_>>(),
        "rows": rows.iter().map(|r| json!({
            "disc": r.disc.id(),
            "name": r.disc.name(),
            "verdict": r.verdict.word(),
            "reasons": r.verdict.reasons().iter().map(|x| json!({
                "text": x.text,
                "source": x.source,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// The `Disc:` lines of the text report: the verdicts, then each reason once.
fn print_disc(rows: Option<&[Row; 3]>, required: &[Disc], out: &mut dyn Write) -> io::Result<()> {
    let Some(rows) = rows else {
        return Ok(());
    };
    let verdicts = rows
        .iter()
        .map(|r| format!("{} {}", r.disc.name(), r.verdict.word()))
        .collect::<Vec<_>>()
        .join(", ");
    let required = if required.is_empty() {
        String::new()
    } else {
        format!(
            " (required: {})",
            required
                .iter()
                .map(|d| d.name())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    writeln!(out, "Disc:              {verdicts}{required}")?;
    let mut said = Vec::new();
    for reason in rows.iter().flat_map(|r| r.verdict.reasons()) {
        if !said.contains(&reason.text) {
            writeln!(out, "                   {}", reason.text)?;
            said.push(reason.text.clone());
        }
    }
    Ok(())
}

/// Records a finding for each disc format the run requires and the stream
/// does not fit.
fn record_required_discs(diag: &mut Tally, rows: Option<&[Row; 3]>, required: &[Disc]) {
    for disc in required {
        let row = rows.and_then(|rows| rows.iter().find(|r| r.disc == *disc));
        if row.is_some_and(|r| r.verdict.is_yes()) {
            continue;
        }
        diag.add(RuleId::DiscRequired, Location::default(), 1, || {
            let reasons = row.map_or_else(
                || "the stream declares nothing to judge".to_string(),
                |r| {
                    r.verdict
                        .reasons()
                        .iter()
                        .map(|x| x.text.as_str())
                        .collect::<Vec<_>>()
                        .join("; ")
                },
            );
            format!(
                "{} {}: {reasons}",
                disc.name(),
                row.map_or("no", |r| r.verdict.word())
            )
        });
    }
}

/// The `diagnostics` object of `verify --json`.
fn diagnostics_json(scan: &scan::Scan, fail_on: Severity) -> Value {
    let d = &scan.diag.tally;
    let rules: Vec<Value> = d
        .iter()
        .map(|(rule, t)| {
            let info = rule.info();
            json!({
                "id": info.id,
                "severity": info.severity.name(),
                "count": t.count,
                "magnitude": t.magnitude,
                "provenance": info.provenance.iter().map(Provenance::kind).collect::<Vec<_>>(),
                "legacy_counter": info.legacy_counter,
                "first": location_json(scan, &t.first.at),
                "first_message": t.first.message,
                "last": location_json(scan, &t.last),
                "listed": t.listed.len(),
                "suppressed": t.suppressed(),
            })
        })
        .collect();
    let findings: Vec<Value> = d
        .iter()
        .flat_map(|(_, t)| t.listed.iter())
        .map(|f| {
            let mut v = location_json(scan, &f.at);
            v["rule"] = json!(f.rule.info().id);
            v["severity"] = json!(f.rule.info().severity.name());
            v["magnitude"] = json!(f.magnitude);
            v["message"] = json!(f.message);
            v
        })
        .collect();
    let counts: serde_json::Map<String, Value> = Severity::ALL
        .iter()
        .map(|s| (s.name().to_string(), json!(d.count_at(*s))))
        .collect();
    json!({
        "schema": 1,
        "fail_on": fail_on.name(),
        "worst": d.worst().map(Severity::name),
        "max_per_rule": d.max_per_rule(),
        "counts": counts,
        "rules": rules,
        "findings": findings,
        "regions": scan.diag.regions.iter().map(|r| region_json(scan, r)).collect::<Vec<_>>(),
        "regions_overflow": scan.diag.regions_overflow,
    })
}

/// The presentations that read a damaged substream (audio), carry the object
/// metadata (metadata), or all of them (lost bytes).
fn presentations_hit(scan: &scan::Scan, region: &Region) -> Vec<usize> {
    let Some(cfg) = scan.config.as_ref() else {
        return Vec::new();
    };
    let map = cfg.presentations;
    (0..MAX_PRESENTATIONS)
        .filter(|&p| map.is_carried(p))
        .filter(|&p| match region.kind {
            RegionKind::Audio => map.mask(p) & region.substreams != 0,
            RegionKind::Metadata => p == 3,
            RegionKind::Lost => true,
        })
        .collect()
}

fn region_json(scan: &scan::Scan, r: &Region) -> Value {
    json!({
        "kind": r.kind.name(),
        "first_unit": r.first_unit,
        "last_unit": r.last_unit,
        "start_seconds": seconds_at(scan, r.first_unit),
        "end_seconds": seconds_at(scan, r.last_unit + 1),
        "substreams": (0..8).filter(|s| r.substreams >> s & 1 == 1).collect::<Vec<_>>(),
        "presentations": presentations_hit(scan, r),
        "rules": r.rules.iter().map(|x| x.info().id).collect::<Vec<_>>(),
        "entry_unit": r.entry_unit,
        "entry_seconds": r.entry_unit.and_then(|u| seconds_at(scan, u)),
        "lost_bytes": r.lost_bytes,
    })
}

/// One damage region as text.
fn region_text(scan: &scan::Scan, r: &Region) -> String {
    let when = |u: u64| seconds_at(scan, u).map_or_else(|| format!("au {u}"), clock);
    let what = match r.kind {
        RegionKind::Lost => format!("{} bytes lost before au {}", r.lost_bytes, r.first_unit),
        RegionKind::Audio | RegionKind::Metadata => {
            let units = if r.first_unit == r.last_unit {
                format!("au {}", r.first_unit)
            } else {
                format!("au {}-{}", r.first_unit, r.last_unit)
            };
            format!(
                "{} {}..{} ({units})",
                r.kind.name(),
                when(r.first_unit),
                when(r.last_unit + 1)
            )
        }
    };
    let hit = presentations_hit(scan, r)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let entry = r.entry_unit.map_or_else(
        || "not clean again before the end".to_string(),
        |u| format!("clean again at au {u} ({})", when(u)),
    );
    let at = if r.kind == RegionKind::Lost {
        format!("{what} ({})", when(r.first_unit))
    } else {
        what
    };
    format!("{at}; presentations {hit}; {entry}")
}

/// The `Findings:` and `Rules:` blocks of the text report: every listed
/// finding, then one line per rule that fired, at most six of them, the
/// heaviest first, so the last lines of the report keep the summary and the
/// verdict.
fn print_diagnostics(scan: &scan::Scan, fail_on: Severity, out: &mut dyn Write) -> io::Result<()> {
    let d = &scan.diag.tally;
    if d.is_empty() {
        return Ok(());
    }
    let mut first = true;
    // findings of an info rule are counted below and listed only when the
    // threshold asks for them: a clean stream's report stays short
    for (rule, t) in d
        .iter()
        .filter(|(r, _)| fail_on == Severity::Info || r.info().severity > Severity::Info)
    {
        for f in &t.listed {
            writeln!(
                out,
                "{}{:<8} {:<26} {}  {}",
                if first {
                    "Findings:          "
                } else {
                    "                   "
                },
                rule.info().severity.name(),
                rule.info().id,
                location_text(scan, &f.at),
                f.message
            )?;
            first = false;
        }
        if t.suppressed() > 0 {
            writeln!(
                out,
                "                   {}: {} listed, {} more not listed (--max-per-rule), last at {}",
                rule.info().id,
                t.listed.len(),
                t.suppressed(),
                location_text(scan, &t.last)
            )?;
        }
    }
    let counts = Severity::ALL
        .iter()
        .rev()
        .map(|s| format!("{} {}", d.count_at(*s), s.name()))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        out,
        "Rules:             {counts} (fail on {})",
        fail_on.name()
    )?;
    let mut fired: Vec<_> = d.iter().collect();
    fired.sort_by_key(|(r, _)| core::cmp::Reverse(r.info().severity));
    for (rule, t) in fired.iter().take(6) {
        let span = if t.count > 1 {
            format!(
                "{} .. {}",
                location_text(scan, &t.first.at),
                location_text(scan, &t.last)
            )
        } else {
            location_text(scan, &t.first.at)
        };
        writeln!(
            out,
            "                   {:<8} {:<26} {:>6}x  {}",
            rule.info().severity.name(),
            rule.info().id,
            t.count,
            span
        )?;
    }
    if fired.len() > 6 {
        writeln!(
            out,
            "                   and {} more rules (verify --json)",
            fired.len() - 6
        )?;
    }
    let regions = &scan.diag.regions;
    let total = regions.len() as u64 + scan.diag.regions_overflow;
    for (k, r) in regions.iter().take(4).enumerate() {
        writeln!(
            out,
            "{}{}",
            if k == 0 {
                format!(
                    "Damage:            {total} region{}; ",
                    if total == 1 { "" } else { "s" }
                )
            } else {
                "                   ".to_string()
            },
            region_text(scan, r)
        )?;
    }
    if total > 4 {
        writeln!(
            out,
            "                   and {} more regions (verify --json)",
            total - 4
        )?;
    }
    Ok(())
}

/// What `verify` found in a TrueHD stream: everything its report says, and
/// the verdict.
#[derive(Debug)]
pub struct Report {
    // on the heap: a scan is large, and a report is handed from frame to frame
    scan: Box<scan::Scan>,
    checks: Option<LosslessChecks>,
    discs: Option<[Row; 3]>,
    elapsed: f64,
    clean: bool,
    fail_on: Severity,
    require_disc: Vec<Disc>,
    census: bool,
}

/// Reads the stream and judges it, and prints nothing. With `decode`, every
/// presentation the stream carries is decoded as well and its lossless checks
/// join the verdict.
pub fn report(source: &Source, opts: &Options) -> Result<Report> {
    let started = Instant::now();
    let (scan, decoded) = if opts.decode {
        scan_beside_the_decodes(source, opts)?
    } else {
        let scan = scan::scan_keeping(source, opts.max_per_rule, opts.trace_fifo.is_some())?;
        (Box::new(scan), None)
    };
    concluded(source.name(), started, scan, decoded, opts)
}

/// [`report`] of a TrueHD stream read once from `input`, which reports call
/// `name`.
///
/// # Errors
/// As [`report`], and what reading gives.
pub fn report_from<R: std::io::Read>(
    name: &str,
    input: crate::pipeline::Once<R>,
    watcher: Option<&Arc<dyn crate::source::Watcher>>,
    opts: &Options,
) -> Result<Report> {
    let started = Instant::now();
    let (scan, decoded) = if opts.decode {
        scan_and_decodes_from(name, input, watcher, opts)?
    } else {
        let mut scanning = scan::Scanning::new(name, opts.max_per_rule, opts.trace_fifo.is_some());
        crate::pipeline::Pass::run(input, name, watcher, &mut [&mut scanning])?;
        (scanning.scan, None)
    };
    concluded(name, started, scan, decoded, opts)
}

/// The report of a scan, and of the decodes beside it, of the stream reports
/// call `name`.
fn concluded(
    name: &str,
    started: Instant,
    mut scan: Box<scan::Scan>,
    decoded: Option<Result<LosslessChecks>>,
    opts: &Options,
) -> Result<Report> {
    if let (Some(out), Some(layouts)) = (&opts.trace_fifo, &scan.layouts) {
        write_trace(out, layouts)?;
    }
    if scan.units == 0 {
        // Nothing framed: the file is not a stream to judge but an unsupported
        // input, exit 2, as it is for every command that reports one.
        return Err(crate::info::no_stream_named(name));
    }
    let checks = match (decoded, opts.decode) {
        (Some(decoded), _) => Some(decoded?),
        // asked for, of a stream without a major sync to decode from
        (None, true) => Some(LosslessChecks::default()),
        (None, false) => None,
    };
    if let Some(c) = &checks {
        record_lossless(&mut scan.diag.tally, c);
    }
    let discs = disc_rows(&scan);
    record_required_discs(&mut scan.diag.tally, discs.as_ref(), &opts.require_disc);
    let elapsed = started.elapsed().as_secs_f64();
    // The verdict is the worst finding against the threshold. Every counter
    // the verdict used to read is a rule at `error` or above, so at the
    // default threshold the two readings are the same one.
    let clean = scan.first_major_sync.is_some() && scan.diag.tally.passes(opts.fail_on);
    debug_assert!(
        opts.fail_on != Severity::Error
            || clean
                == (scan.failures.is_clean()
                    && scan.first_major_sync.is_some()
                    && checks.as_ref().is_none_or(LosslessChecks::is_clean)
                    && !scan.diag.tally.iter().any(|(r, _)| {
                        r.info().legacy_counter.is_none()
                            && r.info().severity >= Severity::Error
                            && !matches!(
                                r,
                                RuleId::DecodeLosslessCheck
                                    | RuleId::DecodeStopped
                                    | RuleId::DecodeMaxBits
                                    | RuleId::DecodeClipped
                            )
                    })),
        "the rule verdict and the counter verdict disagree"
    );
    Ok(Report {
        scan,
        checks,
        discs,
        elapsed,
        clean,
        fail_on: opts.fail_on,
        require_disc: opts.require_disc.clone(),
        census: opts.census,
    })
}

impl Report {
    pub(crate) fn diagnostics(&self) -> &oadec_diag::Tally<RuleId> {
        &self.scan.diag.tally
    }

    /// Whether the stream is of the FBB syntax, Meridian Lossless Packing as
    /// DVD-Audio carries it, and not Dolby TrueHD.
    #[must_use]
    pub fn is_mlp(&self) -> bool {
        self.scan.is_fbb()
    }

    /// Whether the stream is clean.
    #[must_use]
    pub fn clean(&self) -> bool {
        self.clean
    }

    /// How fast the stream was read against its own duration.
    fn speed(&self) -> Option<f64> {
        self.scan
            .duration_seconds()
            .map(|d| d / self.elapsed.max(1e-9))
    }

    /// The report as `verify --json` prints it.
    ///
    /// # Errors
    /// When a part of the report does not serialise, which none does.
    pub fn json(&self) -> Result<Value> {
        let scan: &scan::Scan = &self.scan;
        let mut value = serde_json::to_value(scan)?;
        value["lossless_checks"] = serde_json::to_value(&self.checks)?;
        if let Some(checks) = &self.checks {
            let differences: Vec<_> = checks.matrix_bypass_differences().collect();
            if !differences.is_empty() {
                value["matrix_bypass_differences"] = json!(differences);
            }
        }
        value["diagnostics"] = diagnostics_json(scan, self.fail_on);
        value["buffer"] = buffer_json(scan);
        value["disc"] = disc_json(self.discs.as_ref(), &self.require_disc);
        if self.census {
            value["census"] = crate::census::json(&scan.census, carried_substreams(scan));
        }
        value["missing"] = scan.missing.to_json();
        value["missing_count"] = json!(scan.missing.count());
        let suspect = scan.suspect.end();
        if suspect.count() > 0 {
            value["suspect"] = suspect.to_json();
        }
        value["clean"] = serde_json::json!(self.clean);
        value["seconds"] = serde_json::json!(self.elapsed);
        value["realtime_factor"] = serde_json::json!(self.speed());
        Ok(value)
    }

    /// Prints the report on stdout, as JSON or as text.
    ///
    /// # Errors
    /// As [`Report::json`].
    pub fn print(&self, json: bool, out: &mut dyn Write) -> Result<()> {
        if json {
            writeln!(out, "{}", serde_json::to_string_pretty(&self.json()?)?)?;
            return Ok(());
        }
        self.print_text(out)?;
        Ok(())
    }

    fn print_text(&self, out: &mut dyn Write) -> io::Result<()> {
        let scan: &scan::Scan = &self.scan;
        let (checks, discs, clean) = (&self.checks, &self.discs, self.clean);
        let (elapsed, speed) = (self.elapsed, self.speed());
        writeln!(out, "File:              {}", scan.file)?;
        writeln!(
            out,
            "Access units:      {} ({} major syncs, {} bytes)",
            scan.units, scan.major_syncs, scan.total_unit_bytes
        )?;
        let f = &scan.failures;
        writeln!(out, "Header parity:     {} failures", f.header_parity)?;
        writeln!(
            out,
            "Major sync CRC:    {} failures, {} bad signatures",
            f.major_sync_crc, f.major_sync_signature
        )?;
        writeln!(
            out,
            "Framing:           {} errors, {} configuration changes",
            f.framing_errors, f.config_changes
        )?;
        writeln!(
            out,
            "Extra data:        {} header parity failures, {} truncated, {} Evolution parity failures, {} non-zero padding, {} container errors",
            f.extra_header_parity,
            f.extra_truncated,
            f.extra_evolution_parity,
            f.extra_padding_nonzero,
            f.evolution_container_errors
        )?;
        if scan.extra.oamd_ok > 0 || f.oamd_errors > 0 {
            writeln!(
                out,
                "Object metadata:   {} payloads parsed, {} errors; {} non-unity gains {:?}, {} mutes, {} non-zero sizes",
                scan.extra.oamd_ok,
                f.oamd_errors,
                scan.extra.oamd_gains_db.values().sum::<u64>(),
                scan.extra.oamd_gains_db,
                scan.extra.oamd_muted_updates,
                scan.extra.oamd_sized_updates
            )?;
            crate::scan::print_stale_sizes(scan.extra.oamd_stale_sizes, out)?;
        }
        writeln!(
            out,
            "Sync:              {} resyncs, {} skipped bytes, {} trailing bytes",
            f.resyncs, f.skipped_bytes, f.trailing_bytes
        )?;
        let substreams = scan
            .config
            .as_ref()
            .map_or(0, |c| usize::from(c.substreams));
        for (i, st) in scan.substreams.iter().enumerate().take(substreams) {
            let words = st
                .sync_words
                .iter()
                .map(|(w, n)| format!("{w} x{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            let first = st.first_restart.as_ref().map_or_else(String::new, |r| {
                format!(
                    ", channels {}..={} (matrix {}), error_protect {}",
                    r.min_chan, r.max_chan, r.max_matrix_chan, r.error_protect
                )
            });
            writeln!(
                out,
                "Substream {i}:       {} segments ({} skipped), {} restart headers [{words}]{first}",
                st.segments, st.skipped, st.restart_headers
            )?;
            writeln!(
                out,
                "                   {} blocks (max {} per segment, {} protected), {} matrixing ({} interpolated), up to {} matrices, {} CRC segments, {} terminated ({} with zero samples)",
                st.blocks,
                st.max_blocks_per_segment,
                st.protected_blocks,
                st.matrixing_blocks,
                st.interpolated_blocks,
                st.max_primitive_matrices,
                st.crc_segments,
                st.terminated_segments,
                st.zero_sample_segments
            )?;
        }
        writeln!(
            out,
            "Substream checks:  {} parse errors, {} block bit-count mismatches, {} parity failures, {} CRC failures, {} end-pointer mismatches, {} sample-count mismatches, {} restart flag mismatches, {} bad terminators, {} unexpected tails",
            f.substream_errors,
            f.block_data_bits,
            f.segment_parity,
            f.segment_crc,
            f.segment_end,
            f.sample_count,
            f.restart_flag,
            f.terminator_tail,
            f.unexpected_tail
        )?;
        writeln!(
            out,
            "Coding tools:      {}",
            if scan.coverage.is_empty() {
                "none beyond plain coding".to_string()
            } else {
                scan.coverage.join(", ")
            }
        )?;
        if let Some(c) = checks {
            writeln!(
                out,
                "Lossless checks:   {} evaluated, {} failed, {} skipped{}",
                c.evaluated,
                c.failed,
                c.skipped,
                if c.skipped > 0 { " at branches" } else { "" }
            )?;
            for p in &c.per_presentation {
                if let Some(e) = &p.error {
                    writeln!(
                        out,
                        "                   presentation {}: the decode stopped: {e}",
                        p.presentation
                    )?;
                } else if p.failed > 0
                    && let Some(first) = &p.first_problem
                {
                    writeln!(
                        out,
                        "                   presentation {}: {} failed, first problem: {first}",
                        p.presentation, p.failed
                    )?;
                }
            }
            for d in c.matrix_bypass_differences() {
                writeln!(
                    out,
                    "                   substream {}: 0x31EC bypass changes {} matrix outputs, \
                     the first in access unit {}",
                    d.substream, d.outputs, d.first_au
                )?;
            }
        }
        let t = &scan.timing_stats;
        writeln!(
            out,
            "Timing:            {} input timing jumps, {} output timing jumps, {} valid seamless branches, {} invalid branches, {} duplicate candidates, {} peak rate changes",
            t.input_jumps,
            t.output_jumps,
            t.valid_branches,
            t.invalid_branches,
            t.duplicate_candidates,
            t.peak_rate_changes
        )?;
        for b in t.branches.iter().take(8) {
            writeln!(
                out,
                "                   access unit {}: {} advance {} -> {}{} (step {}, fifo {}, 75ms {}, rate {})",
                b.unit,
                if b.valid {
                    "seamless branch"
                } else {
                    "restart"
                },
                b.prev_advance,
                b.advance,
                if b.rate_change {
                    ", peak data rate changed"
                } else {
                    ""
                },
                b.advance_step,
                b.fifo_duration,
                b.within_75ms,
                b.data_rate
            )?;
        }
        print_buffer(scan, out)?;
        print_disc(discs.as_ref(), &self.require_disc, out)?;
        print_diagnostics(scan, self.fail_on, out)?;
        if let Some(err) = &scan.first_error {
            writeln!(out, "First error:       {err}")?;
        }
        if self.census {
            for (i, line) in crate::census::lines(&scan.census, carried_substreams(scan))
                .iter()
                .enumerate()
            {
                let label = if i == 0 { "Census:" } else { "" };
                writeln!(out, "{label:<19}{line}")?;
            }
        }
        match speed {
            Some(x) => writeln!(out, "Speed:             {elapsed:.2} s ({x:.0}x realtime)")?,
            None => writeln!(out, "Speed:             {elapsed:.2} s")?,
        }
        scan.suspect.end().print(out)?;
        scan.missing.print(out)?;
        if scan.missing.count() > 0 {
            writeln!(out, "{}", crate::integrity::MISSING_PLACE)?;
        }
        writeln!(
            out,
            "Result:            {}",
            if clean { "CLEAN" } else { "NON-CONFORMANT" }
        )?;

        Ok(())
    }
}

// Here and not in `tests`, whose folder is not there (see `oadec-cli`).
#[cfg(test)]
#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_truehd::{AccessUnit, MultiDecoder, Strict};

    /// The access units of `bytes`, and its first major sync.
    fn units_of(bytes: &[u8]) -> (Vec<Unit>, Option<MajorSync>) {
        let mut extractor = oadec_truehd::Extractor::new();
        extractor.push(bytes);
        let mut units = Vec::new();
        while let Ok(Some(unit)) = extractor.next_unit() {
            units.push(unit);
        }
        if let Ok((rest, _)) = extractor.finish() {
            units.extend(rest);
        }
        let ms = units
            .iter()
            .find_map(|u| AccessUnit::parse(&u.bytes, None).ok()?.0.major_sync);
        (units, ms)
    }

    /// The lossless checks of every presentation decoded in one pass
    /// ([`MultiDecoder::decode`]) are what `verify --decode` gives with a
    /// decode of each presentation of its own: counts, the first
    /// problem, where and why a decode stopped, and the samples clipped. On
    /// every TrueHD and MLP fixture, on each with bytes changed in four
    /// places and cut short, and on the streams of the synthesiser's recipes.
    #[test]
    fn the_checks_of_one_pass_are_the_checks_of_a_decode_a_presentation() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
        let mut streams: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
            .expect("the fixtures")
            .map(|e| e.expect("an entry").path())
            .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("thd" | "mlp")))
            .map(|p| (p.display().to_string(), std::fs::read(&p).expect("read")))
            .collect();
        streams.sort();
        assert!(streams.len() >= 9, "{}", streams.len());
        for (name, bytes) in streams.clone() {
            let mut damaged = bytes.clone();
            for k in 1..5 {
                damaged[bytes.len() * k / 5] ^= 0x5A;
            }
            streams.push((format!("{name}, damaged"), damaged));
            streams.push((
                format!("{name}, cut"),
                bytes[..bytes.len() * 2 / 3].to_vec(),
            ));
        }
        for recipe in oadec_synth::recipe::RECIPES {
            let stream = recipe.make().stream().expect("the recipe writes");
            streams.push((recipe.name.to_string(), stream.bytes));
        }
        let mut compared = 0;
        for (name, bytes) in streams {
            let (units, Some(ms)) = units_of(&bytes) else {
                continue;
            };
            let config = StreamConfig::from_major_sync(&ms).expect("a configuration");
            let carried: Vec<usize> = (0..MAX_PRESENTATIONS)
                .filter(|&p| config.presentations.is_carried(p))
                .collect();
            let (to, handed) = std::sync::mpsc::sync_channel(1);
            to.send(units.clone()).expect("handed over");
            drop(to);
            let together = presentations_checks(&carried, &handed);
            let apart = lossless_checks_one_by_one(&units, &ms);
            assert_eq!(format!("{together:?}"), format!("{apart:?}"), "{name}");
            compared += 1;
        }
        assert!(compared > 30, "{compared}");
    }

    /// What `verify --decode` comes to: a session of its own a presentation,
    /// each handed every unit, as the command runs them on a thread each.
    fn lossless_checks_one_by_one(units: &[Unit], ms: &MajorSync) -> Vec<PresentationChecks> {
        let config = StreamConfig::from_major_sync(ms).expect("a configuration");
        (0..MAX_PRESENTATIONS)
            .filter(|&p| config.presentations.is_carried(p))
            .map(|p| {
                let (to, handed) = std::sync::mpsc::sync_channel(1);
                to.send(Arc::new(units.to_vec())).expect("handed over");
                drop(to);
                presentation_checks(p, &handed)
            })
            .collect()
    }

    /// `error` and the errors under it, as `{:#}` of an `anyhow::Error` made of
    /// it with `context` says them.
    fn said_of(context: &str, error: &dyn std::error::Error) -> String {
        let mut words = format!("{context}: {error}");
        let mut cause = error.source();
        while let Some(c) = cause {
            words.push_str(&format!(": {c}"));
            cause = c.source();
        }
        words
    }

    /// One presentation of [`presentations_checks`]: where its decode stands.
    #[derive(Debug)]
    struct Track {
        presentation: usize,
        error: Option<String>,
        clipped: u64,
        /// The decoder's counters where the decode stopped at a fault.
        stats: Option<oadec_truehd::DecodeStats>,
        stopped: bool,
    }

    /// Decodes every presentation of `carried` from the units handed over, in
    /// one pass, and says what the lossless checks of each came to. A
    /// presentation whose decode stops at a fault takes no more units, as a
    /// decode of its own would: its counters are the ones it had there, and the
    /// others go on without it.
    fn presentations_checks(
        carried: &[usize],
        units: &std::sync::mpsc::Receiver<Vec<Unit>>,
    ) -> Vec<PresentationChecks> {
        let mut tracks: Vec<Track> = carried
            .iter()
            .map(|&presentation| Track {
                presentation,
                error: None,
                clipped: 0,
                stats: None,
                stopped: false,
            })
            .collect();
        let mut decoder: Option<MultiDecoder> = None;
        'stream: for handed in units {
            for unit in &handed {
                if decoder.is_none() {
                    // what a session does with the first unit of a decode
                    let made = AccessUnit::parse(&unit.bytes, None)
                        .map_err(anyhow::Error::from)
                        .and_then(|(au, _)| {
                            au.major_sync.ok_or_else(|| {
                                anyhow::anyhow!("the stream does not start with a major sync")
                            })
                        })
                        .and_then(|ms| Ok(MultiDecoder::new(&ms, carried)?));
                    match made {
                        Ok(made) => decoder = Some(made),
                        Err(e) => {
                            for track in &mut tracks {
                                track.error = Some(format!("{e:#}"));
                                track.stopped = true;
                            }
                            break 'stream;
                        }
                    }
                }
                let Some(d) = decoder.as_mut() else {
                    break 'stream;
                };
                let context = format!("decoding access unit at byte {}", unit.offset);
                let mut stopped_here = Vec::new();
                match d.decode(&unit.bytes) {
                    Err(e) => {
                        let words = said_of(&context, &e);
                        for track in tracks.iter_mut().filter(|t| !t.stopped) {
                            track.error = Some(words.clone());
                            track.stopped = true;
                            stopped_here.push(track.presentation);
                        }
                    }
                    Ok(out) => {
                        for track in tracks.iter_mut().filter(|t| !t.stopped) {
                            match out.presentation(track.presentation) {
                                // counted with the rule every writer clamps by,
                                // so the count is the one `decode` reports for
                                // the same presentation; a duplicate is dropped
                                Some(Strict::Samples(decoded)) if !decoded.duplicate => {
                                    for row in decoded.pcm {
                                        for &v in &row[..decoded.channels] {
                                            track.clipped +=
                                                u64::from(oadec_spatial::clamp_i24(v).1);
                                        }
                                    }
                                }
                                Some(Strict::Samples(_)) => {}
                                Some(Strict::Fault(e)) => {
                                    track.error = Some(said_of(&context, e));
                                    track.stopped = true;
                                    stopped_here.push(track.presentation);
                                }
                                Some(Strict::Gone) | None => {
                                    let gone = oadec_truehd::Error::PresentationGone {
                                        presentation: track.presentation,
                                    };
                                    track.error = Some(said_of(&context, &gone));
                                    track.stopped = true;
                                    stopped_here.push(track.presentation);
                                }
                            }
                        }
                    }
                }
                for track in tracks
                    .iter_mut()
                    .filter(|t| stopped_here.contains(&t.presentation))
                {
                    track.stats = d.stats(track.presentation).cloned();
                }
                if tracks.iter().all(|t| t.stopped) {
                    break 'stream;
                }
            }
        }
        tracks
            .into_iter()
            .map(|track| {
                let stats = track
                    .stats
                    .or_else(|| decoder.as_ref()?.stats(track.presentation).cloned());
                match stats {
                    Some(s) => PresentationChecks {
                        presentation: track.presentation,
                        evaluated: s.lossless_checks,
                        failed: s.lossless_mismatches,
                        skipped: s.lossless_checks_skipped,
                        first_problem: s.first_problem,
                        error: track.error,
                        max_bits_violations: s.max_bits_violations,
                        clipped: track.clipped,
                        matrix_bypass_differences: s.matrix_bypass_differences,
                    },
                    None => PresentationChecks {
                        presentation: track.presentation,
                        evaluated: 0,
                        failed: 0,
                        skipped: 0,
                        first_problem: None,
                        error: track.error,
                        max_bits_violations: 0,
                        clipped: track.clipped,
                        matrix_bypass_differences: Default::default(),
                    },
                }
            })
            .collect()
    }

    fn fixture(name: &str) -> Source {
        Source::file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures")
                .join(name),
        )
    }

    /// The same bytes, held in memory under the name of the file.
    fn in_memory(file: &Source) -> Source {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file.open().expect("opened"), &mut bytes).expect("read");
        Source::memory(file.name(), bytes)
    }

    /// One stream of each syntax the commands read.
    const STREAMS: [&str; 4] = [
        "truehd-20-44k.thd",
        "mlp-51-96k.mlp",
        "authored-scene.mlp",
        "authored-scene.ec3",
    ];

    fn said(check: &StreamCheck) -> Value {
        serde_json::to_value(check).expect("a value")
    }

    /// What the decode of one presentation of a stream says of its lossless
    /// checks, decoded by itself from the first unit to the last.
    fn alone(source: &Source, presentation: usize) -> Value {
        let mut session = Session::new(presentation, false, Order::Stream);
        let mut error = None;
        let mut clipped = 0u64;
        input::for_each_unit(source, |unit| {
            if error.is_some() {
                return Ok(());
            }
            match session.decode(&unit, &mut std::io::sink()) {
                Ok(Some(frame)) => {
                    for row in frame.pcm {
                        for &ch in frame.order {
                            clipped += u64::from(oadec_spatial::clamp_i24(row[ch]).1);
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => error = Some(format!("{e:#}")),
            }
            Ok(())
        })
        .expect("read");
        let stats = session.stats();
        json!({
            "presentation": presentation,
            "evaluated": stats.map_or(0, |s| s.lossless_checks),
            "failed": stats.map_or(0, |s| s.lossless_mismatches),
            "skipped": stats.map_or(0, |s| s.lossless_checks_skipped),
            "first_problem": stats.and_then(|s| s.first_problem.clone()),
            "error": error,
            "max_bits_violations": stats.map_or(0, |s| s.max_bits_violations),
            "clipped": clipped,
        })
    }

    /// What `verify --decode` says of a presentation is what the decode of
    /// that presentation says by itself. The presentations of a stream are
    /// decoded side by side, each from the units all of them are given, and
    /// one that stops at a fault stops alone: the others go on to the end.
    #[test]
    fn the_presentations_side_by_side_say_what_each_says_alone() {
        let mut one_stopped_and_another_went_on = 0;
        let mut presentations = 0;
        // A stream as it is (place 0), and with a bit turned so many eighths
        // of the way through it, or (place 8) in one of its last units, which
        // are handed to the decodes after the last full hand-over. Of the
        // stream of four presentations, the bit at seven eighths stops two
        // and leaves two; the streams of one presentation stop at theirs.
        let streams: [(&str, &[usize]); 4] = [
            ("authored-scene.mlp", &[0, 4, 7, 8]),
            ("truehd-51-88k.thd", &[0, 2]),
            ("mlp-51-96k.mlp", &[0, 2]),
            ("truehd-20-44k.thd", &[3]),
        ];
        for (name, places) in streams {
            let mut whole = Vec::new();
            std::io::Read::read_to_end(&mut fixture(name).open().expect("opened"), &mut whole)
                .expect("read");
            for &n in places {
                let mut bytes = whole.clone();
                if n > 0 {
                    let at = match n {
                        8 => bytes.len() - 700,
                        _ => bytes.len() * n / 8 + 3,
                    };
                    bytes[at] ^= 0x10;
                }
                let source = Source::memory(name, bytes);
                let options = Options {
                    decode: true,
                    ..Options::default()
                };
                let report = report(&source, &options).expect("a report");
                let checks = report.checks.as_ref().expect("asked for");
                let carried: Vec<usize> = checks
                    .per_presentation
                    .iter()
                    .map(|p| p.presentation)
                    .collect();
                assert!(carried.is_sorted_by(|a, b| a < b), "{name}: {carried:?}");
                assert!(!carried.is_empty(), "{name}");
                for said in &checks.per_presentation {
                    assert_eq!(
                        serde_json::to_value(said).expect("a value"),
                        alone(&source, said.presentation),
                        "{name}, stream {n}, presentation {}",
                        said.presentation
                    );
                }
                let sum = |of: fn(&PresentationChecks) -> u64| -> u64 {
                    checks.per_presentation.iter().map(of).sum()
                };
                assert_eq!(checks.evaluated, sum(|p| p.evaluated), "{name}, stream {n}");
                assert_eq!(checks.failed, sum(|p| p.failed), "{name}, stream {n}");
                assert_eq!(checks.skipped, sum(|p| p.skipped), "{name}, stream {n}");
                let stopped = checks
                    .per_presentation
                    .iter()
                    .filter(|p| p.error.is_some())
                    .count();
                if stopped > 0 && stopped < carried.len() {
                    one_stopped_and_another_went_on += 1;
                }
                presentations += carried.len();
            }
        }
        assert_eq!(presentations, 23);
        assert_eq!(one_stopped_and_another_went_on, 1);
    }

    /// A stream read from memory is the stream read from its file: the checks
    /// say the same of both, and the report of a scan is the same text.
    #[test]
    fn a_stream_in_memory_is_checked_as_its_file_is() {
        for name in STREAMS {
            let file = fixture(name);
            let memory = in_memory(&file);
            let of_file = delivery_check(&file, false, &|| true)
                .expect("checked")
                .verdict;
            let of_memory = delivery_check(&memory, false, &|| true)
                .expect("checked")
                .verdict;
            assert_eq!(said(&of_file), said(&of_memory), "{name}");
            if name.ends_with(".ec3") {
                continue;
            }
            let report = |source: &Source| {
                serde_json::to_string(&scan::scan(source).expect("scanned")).expect("a report")
            };
            assert_eq!(report(&file), report(&memory), "{name}");
        }
    }

    /// A check that is told to stop gives the stream up at the first access
    /// unit or syncframe it comes to.
    #[test]
    fn a_check_told_to_stop_gives_the_stream_up_at_once() {
        for name in STREAMS {
            let asked = std::cell::Cell::new(0u32);
            let stopped = delivery_check(&fixture(name), false, &|| {
                asked.set(asked.get() + 1);
                false
            });
            let error = stopped.expect_err("given up");
            assert_eq!(asked.get(), 1, "{name}");
            assert!(
                format!("{error:#}").contains("given up"),
                "{name}: {error:#}"
            );
        }
    }

    /// On a thread of its own the check gives the verdict it gives here.
    #[test]
    fn a_check_that_is_joined_gives_the_verdict_of_the_check() {
        for name in STREAMS {
            let source = fixture(name);
            let here = delivery_check(&source, false, &|| true)
                .expect("checked")
                .verdict;
            let there = join_stream_check(spawn_stream_check(&source)).expect("checked");
            assert_eq!(said(&here), said(&there), "{name}");
        }
    }

    /// The thread reads the flag its handle holds: one started under a flag
    /// that is already set gives the stream up without a verdict.
    #[test]
    fn a_check_on_its_thread_stops_when_its_flag_is_set() {
        for name in STREAMS {
            let check = spawn_under(&fixture(name), Arc::new(AtomicBool::new(true)), false);
            let error = join_stream_check(check).expect_err("given up");
            assert!(
                format!("{error:#}").contains("given up"),
                "{name}: {error:#}"
            );
        }
    }

    /// The thread of a check does not outlive its handle: one that is dropped
    /// is told to stop and waited for.
    #[test]
    fn a_check_that_is_dropped_is_stopped_and_waited_for() {
        for name in STREAMS {
            let check = spawn_stream_check(&in_memory(&fixture(name)));
            let given_up = Arc::clone(&check.given_up);
            drop(check);
            assert!(given_up.load(Ordering::Relaxed), "{name}: told to stop");
            // the thread held the other handle on the flag, and it has ended
            assert_eq!(Arc::strong_count(&given_up), 1, "{name}");
        }
    }

    /// The decodes of `verify --decode` of a stream read once, lent `units`
    /// one at a time as a pass lends them: what the scan and the decodes
    /// came to.
    fn beside(units: &[Unit]) -> (Box<scan::Scan>, Option<Result<LosslessChecks>>) {
        use crate::pipeline::{Codec, Framed, Head, PassEnd, Stage, UnitRef};
        std::thread::scope(|scope| {
            let mut beside = Beside {
                scope,
                scanning: scan::Scanning::new("lent", Tally::DEFAULT_MAX_PER_RULE, false),
                first: None,
                hand: None,
                refused: None,
            };
            for (index, unit) in units.iter().enumerate() {
                let lent = UnitRef {
                    index: index as u64,
                    offset: unit.offset,
                    bytes: &unit.bytes,
                    head: Head::TrueHd(unit),
                    crc: None,
                };
                beside.unit(&lent).expect("lent");
            }
            let end = PassEnd {
                codec: Codec::TrueHd,
                bytes: 0,
                units: units.len() as u64,
                framed: Framed::TrueHd(input::PassSummary {
                    stats: oadec_truehd::ExtractStats::default(),
                    trailing_bytes: 0,
                    final_gap: None,
                    file_bytes: 0,
                }),
            };
            beside.finish(&end).expect("finished");
            let checks = match (beside.hand, beside.refused) {
                (Some(hand), _) => Some(Ok(summed(hand.end()))),
                (None, Some(e)) => Some(Err(e)),
                (None, None) => None,
            };
            (beside.scanning.scan, checks)
        })
    }

    /// A first access unit that does not parse, which no framer of a file
    /// has been seen to hand out (it locks on a major sync whose check
    /// holds): the scan has the first major sync only at the unit after
    /// it, and the decodes that begin there are handed the first unit,
    /// which was held for them, and stop at it, as a decode of a file of
    /// the same units does. Without any major sync no decode begins, and
    /// nothing is held past the end.
    #[test]
    fn the_first_unit_is_held_for_decodes_that_begin_after_it() {
        let mut whole = Vec::new();
        std::io::Read::read_to_end(
            &mut fixture("truehd-51-88k.thd").open().expect("opened"),
            &mut whole,
        )
        .expect("read");
        let (units, ms) = units_of(&whole);
        let ms = ms.expect("a major sync");
        // a unit whose length says more than it holds does not parse
        let broken = Unit {
            offset: 0,
            bytes: vec![0x0F, 0xFF, 0, 0, 0, 0, 0, 0],
            has_major_sync: false,
            resynced: false,
            gap_before: None,
        };
        let parse_error = AccessUnit::parse(&broken.bytes, None)
            .expect_err("it does not parse")
            .to_string();
        let mut lent = vec![broken.clone()];
        lent.extend(units.iter().cloned());
        let (scan, checks) = beside(&lent);
        assert_eq!(scan.units, lent.len() as u64);
        assert_eq!(scan.first_major_sync.as_ref(), Some(&ms));
        let checks = checks.expect("the decodes began").expect("they could");
        // every presentation carried, each stopped at the first unit
        let carried = (0..MAX_PRESENTATIONS)
            .filter(|&p| {
                StreamConfig::from_major_sync(&ms)
                    .unwrap()
                    .presentations
                    .is_carried(p)
            })
            .count();
        assert_eq!(checks.per_presentation.len(), carried);
        for p in &checks.per_presentation {
            assert_eq!(
                p.error.as_deref(),
                Some(parse_error.as_str()),
                "{}",
                p.presentation
            );
            assert_eq!(p.evaluated, 0);
        }
        // what a decode of the same units, all of them handed over, says
        let handed = std::thread::scope(|scope| {
            let mut hand = hand_over(scope, &ms).expect("begun");
            for unit in &lent {
                hand.take(unit.clone());
            }
            hand.end()
        });
        assert_eq!(
            serde_json::to_value(&checks.per_presentation).unwrap(),
            serde_json::to_value(&handed).unwrap()
        );
        // the stream as it is: the decodes begin at the first unit
        let (_, as_is) = beside(&units);
        assert!(as_is.expect("begun").expect("could").evaluated > 0);
        // and no major sync at all: no decode, as the file path has none
        let (scan, none) = beside(&[broken.clone(), broken]);
        assert!(scan.first_major_sync.is_none());
        assert!(none.is_none());
    }

    /// A reader that gives at most `most` bytes a read, as a pipe does.
    struct Dribble {
        bytes: Vec<u8>,
        at: usize,
        most: usize,
    }

    impl io::Read for Dribble {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.most.min(buf.len()).min(self.bytes.len() - self.at);
            buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    /// Every TrueHD and MLP stream of the tests whole, with bytes changed
    /// in four places, and cut short.
    fn truehd_streams() -> Vec<(String, Vec<u8>)> {
        let mut streams = Vec::new();
        for name in STREAMS.iter().filter(|n| !n.ends_with(".ec3")) {
            let mut bytes = Vec::new();
            io::Read::read_to_end(&mut fixture(name).open().expect("opened"), &mut bytes)
                .expect("read");
            let mut damaged = bytes.clone();
            for k in 1..5 {
                damaged[bytes.len() * k / 5] ^= 0x5A;
            }
            let cut = bytes[..bytes.len() * 2 / 3].to_vec();
            streams.push(((*name).to_string(), bytes));
            streams.push((format!("{name}, damaged"), damaged));
            streams.push((format!("{name}, cut"), cut));
        }
        streams
    }

    /// Round 11: the checks a pass hands its bytes through a tee give the
    /// verdict the checks of a file of the stream give, followed or not,
    /// however the reads of the pass cut it.
    #[test]
    fn the_checks_handed_what_a_tee_reads_judge_as_over_the_file() {
        let mut judged = 0;
        for (name, bytes) in truehd_streams() {
            for followed in [false, true] {
                let file = join_stream_check(
                    spawn_stream_check_of(&Source::memory(name.as_str(), bytes.clone()), followed)
                        .expect("opened"),
                )
                .expect("checked");
                for most in [4096, TEE_PIECE - 1, TEE_PIECE + 5, 4 << 20] {
                    let from = Dribble {
                        bytes: bytes.clone(),
                        at: 0,
                        most,
                    };
                    let (mut tee, checking) = CheckingThread::tee(from, &name, followed);
                    let mut read = Vec::new();
                    io::Read::read_to_end(&mut tee, &mut read).expect("read");
                    assert_eq!(read, bytes, "{name}: the pass reads what it read");
                    drop(tee);
                    let (tee, _) = checking.timing_verdict().expect("checked");
                    assert_eq!(said(&tee), said(&file), "{name}, {most}, {followed}");
                    judged += 1;
                }
            }
        }
        assert_eq!(judged, 3 * 3 * 2 * 4);
    }

    /// What walks were told: their name, their total and the bytes at their
    /// end.
    type Walks = Arc<std::sync::Mutex<Vec<(&'static str, u64, u64)>>>;

    /// A watcher that keeps what it is told of every walk.
    #[derive(Debug, Default)]
    struct Told {
        walks: Walks,
    }

    struct Telling {
        of: Walks,
        what: &'static str,
        total: u64,
    }

    impl Watcher for Told {
        fn begin(&self, what: &'static str, total: u64) -> Box<dyn Walk> {
            let of = Arc::clone(&self.walks);
            Box::new(Telling { of, what, total })
        }

        fn wants_diagnostics(&self) -> bool {
            true
        }
    }

    impl Walk for Telling {
        fn at(&mut self, _done: u64) {}

        fn finish(&mut self, done: u64) {
            let walk = (self.what, self.total, done);
            self.of.lock().expect("no panic").push(walk);
        }
    }

    /// Round 22: the checks beside an object output read the file that had
    /// the name when they began: one renamed, deleted or replaced right after
    /// is judged as one that stays. They tell the watcher what a walk over
    /// the file tells it, and keep what they find for the delivery to say.
    #[test]
    fn r22_p1_the_checks_read_the_file_that_had_the_name_when_they_began() {
        let dir = std::env::temp_dir().join(format!("oadec-r22-checks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("in.thd");
        let mut judged = 0;
        for (name, bytes) in truehd_streams() {
            let total = bytes.len() as u64;
            for round in 0..3 {
                std::fs::write(&path, &bytes).expect("written");
                let told = Arc::new(Told::default());
                let source = Source::file(&path).watched(Arc::clone(&told) as Arc<dyn Watcher>);
                let stays = delivery_check(&source, false, &|| true).expect("checked");
                let check = spawn_stream_check_of(&source, false).expect("opened");
                match round {
                    0 => std::fs::remove_file(&path).expect("deleted"),
                    1 => std::fs::rename(&path, dir.join("moved")).expect("renamed"),
                    _ => {
                        std::fs::rename(&path, dir.join("moved")).expect("renamed");
                        std::fs::write(&path, b"another file").expect("written");
                    }
                }
                let gone =
                    join_delivery_check(check).unwrap_or_else(|e| panic!("{name}, {round}: {e:#}"));
                assert_eq!(said(&gone.verdict), said(&stays.verdict), "{name}, {round}");
                assert_eq!(gone.diagnostics, stays.diagnostics, "{name}, {round}");
                assert_eq!(gone.unlisted, stays.unlisted, "{name}, {round}");
                assert_eq!(
                    gone.timing_warnings.entries().collect::<Vec<_>>(),
                    stays.timing_warnings.entries().collect::<Vec<_>>()
                );
                judged += usize::from(!gone.diagnostics.is_empty());
                let walks = told.walks.lock().expect("no panic");
                assert_eq!(*walks, [("reading", total, total); 2], "{name}, {round}");
            }
        }
        assert!(judged > 0, "no stream had a diagnostic");
        std::fs::remove_dir_all(&dir).expect("removed");
        let e = spawn_stream_check_of(&Source::file(&path), false).expect_err("no file");
        assert_eq!(e.to_string(), format!("opening {}", path.display()));
    }

    /// Round 22: the watcher of the checks is told the size of the file they
    /// read, and not that of one that has its name since.
    #[test]
    fn r22_p1_the_size_told_is_that_of_the_file_that_is_read() {
        let dir = std::env::temp_dir().join(format!("oadec-r22-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("in.thd");
        let (_, bytes) = truehd_streams().swap_remove(0);
        for replaced in [false, true] {
            std::fs::write(&path, &bytes).expect("written");
            let told = Arc::new(Told::default());
            let source = Source::file(&path).watched(Arc::clone(&told) as Arc<dyn Watcher>);
            let reader = source.open().expect("opened");
            std::fs::remove_file(&path).expect("deleted");
            if replaced {
                std::fs::write(&path, b"another file").expect("written");
            }
            let source = read_by(&source, reader).expect("read");
            delivery_check(&source, false, &|| true).expect("checked");
            let walks = told.walks.lock().expect("no panic");
            let total = bytes.len() as u64;
            assert!(walks.iter().all(|w| *w == ("reading", total, total)));
            assert!(!walks.is_empty());
        }
        std::fs::remove_dir_all(&dir).expect("removed");
    }

    /// Round 22: an input that opens and cannot be read is named, and an
    /// object output stops there: no folder is made for it.
    #[test]
    fn r22_p1_an_input_that_cannot_be_read_is_named_before_the_decode() {
        let dir = std::env::temp_dir().join(format!("oadec-r22-unread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("in.thd");
        // Windows reads nothing another handle has locked, and opens no
        // folder; elsewhere a folder opens, and gives no bytes
        let locked = cfg!(windows).then(|| {
            std::fs::write(&path, [0; 64]).expect("written");
            let file = std::fs::File::open(&path).expect("opened");
            file.lock().expect("locked");
            file
        });
        if locked.is_none() {
            std::fs::create_dir(&path).expect("a folder");
        }
        let source = Source::file(&path);
        let named = format!("reading {}", path.display());
        let e = spawn_stream_check_of(&source, false).expect_err("not read");
        assert_eq!(e.to_string(), named);
        let out = dir.join("out");
        let opts = crate::damf::Options::default();
        let e = crate::damf::write(&source, &out.join("film"), &opts, &mut io::sink())
            .expect_err("not read");
        assert_eq!(e.to_string(), named);
        assert!(!out.exists());
        drop(locked);
        std::fs::remove_dir_all(&dir).expect("removed");
    }

    /// Round 22: so do the checks of a track of a Matroska file.
    #[test]
    fn r22_p1_the_checks_read_the_track_that_was_there_when_they_began() {
        let dir = std::env::temp_dir().join(format!("oadec-r22-track-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("in.mkv");
        for name in STREAMS.iter().filter(|n| !n.ends_with(".ec3")) {
            let mut bytes = Vec::new();
            io::Read::read_to_end(&mut fixture(name).open().expect("opened"), &mut bytes)
                .expect("read");
            let clusters: Vec<_> = mkv::frames(&bytes, true)
                .chunks(50)
                .map(|frames| {
                    let block = |f: &&[u8]| mkv::simple(1, 0, mkv::Lacing::None, &[f]);
                    mkv::cluster(0, &frames.iter().map(block).collect::<Vec<_>>())
                })
                .collect();
            let file = mkv::file(&[mkv::track(1, mkv::AUDIO, "A_TRUEHD", &[])], &clusters);
            for replaced in [false, true] {
                std::fs::write(&path, &file).expect("written");
                let told = Arc::new(Told::default());
                let source = Source::named(&path, None).expect("a track");
                let source = source.watched(Arc::clone(&told) as Arc<dyn Watcher>);
                let stays = delivery_check(&source, false, &|| true).expect("checked");
                let check = spawn_stream_check_of(&source, false).expect("opened");
                std::fs::remove_file(&path).expect("deleted");
                if replaced {
                    std::fs::write(&path, b"another file").expect("written");
                }
                let gone = join_delivery_check(check).expect("checked");
                assert_eq!(said(&gone.verdict), said(&stays.verdict), "{name}");
                assert_eq!(gone.diagnostics, stays.diagnostics, "{name}");
                let walks = told.walks.lock().expect("no panic");
                let total = file.len() as u64;
                assert_eq!(*walks, [("reading", total, total); 2], "{name}");
            }
        }
        std::fs::remove_dir_all(&dir).expect("removed");
    }

    /// A tee dropped before it read the end of the stream (the pass failed)
    /// gives its checks no verdict: what they were handed is not the stream.
    #[test]
    fn the_checks_of_a_tee_dropped_before_the_end_give_no_verdict() {
        let (name, bytes) = truehd_streams().swap_remove(0);
        for read in [0, 1, bytes.len() / 2, bytes.len()] {
            let from = Dribble {
                bytes: bytes.clone(),
                at: 0,
                most: 1000,
            };
            let (tee, checking) = CheckingThread::tee(from, &name, false);
            let mut part = Vec::new();
            io::Read::read_to_end(&mut io::Read::take(tee, read as u64), &mut part).expect("read");
            assert_eq!(part.len(), read);
            let error = checking.timing_verdict().expect_err("no verdict");
            assert!(
                format!("{error:#}").contains(PASS_STOPPED),
                "{read}: {error:#}"
            );
        }
    }

    /// What a tee hands on is the bytes it read, in pieces of
    /// [`TEE_PIECE`] but the last, which bound what waits for the checks
    /// however large the reads; then the end, once; and the stream handed
    /// is read as those bytes, and as its end as often as it is read past
    /// it.
    #[test]
    fn a_tee_hands_on_what_it_reads_in_bounded_pieces_and_then_the_end() {
        for len in [0, 17, TEE_PIECE, 3 * TEE_PIECE + 17] {
            let bytes: Vec<u8> = (0..len).map(|i| (i ^ (i >> 9)) as u8).collect();
            for most in [1000, TEE_PIECE - 1, TEE_PIECE, 4 << 20] {
                let (to, pieces) = std::sync::mpsc::sync_channel(1000);
                let mut tee = Tee {
                    from: Dribble {
                        bytes: bytes.clone(),
                        at: 0,
                        most,
                    },
                    to: Some(to),
                    piece: Vec::new(),
                };
                let mut read = Vec::new();
                io::Read::read_to_end(&mut tee, &mut read).expect("read");
                assert_eq!(read, bytes);
                // read past the end, the tee tells nothing more
                assert_eq!(io::Read::read(&mut tee, &mut [0u8; 8]).expect("read"), 0);
                drop(tee);
                let handed: Vec<Piece> = pieces.iter().collect();
                let (end, bytes_of) = handed.split_last().expect("the end");
                assert!(matches!(end, Piece::End), "{len}, {most}");
                let sizes: Vec<usize> = bytes_of
                    .iter()
                    .map(|p| match p {
                        Piece::Bytes(b) => b.len(),
                        Piece::End => panic!("{len}, {most}: the end before the last"),
                    })
                    .collect();
                assert_eq!(sizes.len(), len.div_ceil(TEE_PIECE), "{len}, {most}");
                if let Some((last, whole)) = sizes.split_last() {
                    assert!(whole.iter().all(|&s| s == TEE_PIECE), "{len}, {most}");
                    assert!((1..=TEE_PIECE).contains(last), "{len}, {most}");
                }
                // the same, as the thread of the checks reads it
                let (to, pieces) = std::sync::mpsc::sync_channel(1000);
                for piece in handed {
                    to.send(piece).expect("sent");
                }
                drop(to);
                let mut handed = Handed {
                    pieces,
                    piece: Vec::new(),
                    at: 0,
                    ended: false,
                };
                let mut again = Vec::new();
                io::Read::read_to_end(&mut handed, &mut again).expect("read");
                assert_eq!(again, bytes, "{len}, {most}");
                for _ in 0..2 {
                    assert_eq!(
                        io::Read::read(&mut handed, &mut [0u8; 8]).expect("the end"),
                        0
                    );
                }
            }
        }
    }

    /// Checks that stopped (an error of their own, given at the verdict)
    /// hold nothing up: the pass reads on through the tee as before.
    #[test]
    fn a_tee_whose_checks_stopped_reads_on() {
        let bytes: Vec<u8> = (0..(2 * TEE_PIECE + 3)).map(|i| i as u8).collect();
        let (to, pieces) = std::sync::mpsc::sync_channel(0);
        drop(pieces);
        let mut tee = Tee {
            from: Dribble {
                bytes: bytes.clone(),
                at: 0,
                most: 5000,
            },
            to: Some(to),
            piece: Vec::new(),
        };
        let mut read = Vec::new();
        io::Read::read_to_end(&mut tee, &mut read).expect("read");
        assert_eq!(read, bytes);
        assert!(
            tee.to.is_none(),
            "nothing more is handed to a thread that stopped"
        );
    }
}
