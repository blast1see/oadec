//! One verdict on a decode, shared by every command that delivers audio.
//!
//! Integrity was detected everywhere and reached almost nothing. `verify` read
//! every counter and exited 7; `decode` re-derived a narrower rule of its own
//! and exited 0 while printing the same CRC failure; the object path read no
//! integrity flag at all and produced Atmos objects and metadata from corrupted
//! frames without saying a word. The fix is not more checks -- the checks were
//! there -- but one place that turns them into a verdict, and one exit code
//! that every delivery path uses.
//!
//! The object outputs add a second question: did the file carry the whole
//! programme? A DAMF set or ADM file written with a declared loss (an ISF
//! element dropped, a programme outside the profile) is sound but incomplete,
//! and says so with its own exit code.
//!
//! See `docs/exit-codes.md` for the policy this implements.

use crate::burst::SuspectList;
use crate::output::{Cut, Delivered};
use oadec_spatial::LossLedger;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The outcome of a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing wrong, nothing missing.
    Clean,
    /// Sound, but written with a declared loss.
    Lossy,
    /// An integrity fault affects what was delivered.
    Faulty,
}

impl Verdict {
    /// The verdict of a delivery that has no loss ledger.
    #[must_use]
    pub const fn from_clean(clean: bool) -> Self {
        if clean { Self::Clean } else { Self::Faulty }
    }

    /// The process exit code.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Clean => 0,
            Self::Lossy => 4,
            Self::Faulty => 7,
        }
    }
}

/// What says that a part of the programme is missing from the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingBasis {
    /// The sequence counter of the JOC payloads.
    JocSequence,
    /// The output clock of the TrueHD access units.
    OutputTiming,
    /// Bytes that formed no unit were passed over.
    SkippedBytes,
}

impl MissingBasis {
    /// The name a report gives it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::JocSequence => "joc_sequence_counter",
            Self::OutputTiming => "output_timing",
            Self::SkippedBytes => "skipped_bytes",
        }
    }
}

/// A part of the programme the stream does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missing {
    /// The first byte of the unit after it, in the input.
    pub byte_offset: u64,
    /// The first sample after it, per channel, counted from the first of the
    /// output; `None` where no output says it.
    pub sample: Option<u64>,
    /// Its samples per channel; `None` where the stream does not settle how
    /// many there are, which is never guessed.
    pub samples: Option<u64>,
    /// The output holds silence of that length in its place.
    pub filled: bool,
    /// Why a decode that was asked to fill it left it as it is.
    pub unfilled: Option<&'static str>,
    pub basis: MissingBasis,
}

impl Missing {
    /// What is said of it.
    #[must_use]
    pub fn words(&self) -> String {
        let length = self.samples.map_or_else(
            || "a part of unknown length".to_owned(),
            |n| format!("{n} samples"),
        );
        let made = match self.unfilled {
            _ if self.filled => ", with silence in its place".to_owned(),
            Some(why) => format!(", not filled: {why}"),
            None => String::new(),
        };
        format!(
            "{length} of the programme missing before byte {}{made}",
            self.byte_offset
        )
    }

    /// The entry of a report. `unfilled` is there where a decode was asked to
    /// fill the part and did not.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = json!({
            "byte_offset": self.byte_offset,
            "sample": self.sample,
            "samples": self.samples,
            "filled": self.filled,
            "basis": self.basis.name(),
        });
        if let Some(why) = self.unfilled {
            entry["unfilled"] = json!(why);
        }
        entry
    }
}

/// What the place of a missing part is, said once after the parts.
pub(crate) const MISSING_PLACE: &str = "note: a missing part is told of where the stream shows it; what plays right before that place can be damaged too";

/// The missing parts a report lists; the others are counted.
pub(crate) const MISSING_LISTED: usize = 256;

/// What a decode found wrong.
///
/// A finding is anything that makes the delivered output untrustworthy: a
/// failed check word, a frame that would not decode, a byte of the file that
/// was skipped, a metadata payload that would not parse. Recoverable output is
/// still written -- throwing away audio that decodes is the wrong trade, and
/// the project already argued that once over a frame that ends inside its own
/// tail -- but the run says what happened and does not exit clean.
#[derive(Debug, Default, Clone)]
pub struct Findings {
    entries: Vec<String>,
    first: Option<String>,
    lossy: bool,
    missing: Vec<Missing>,
    missing_count: u64,
    suspect: SuspectList,
    /// The length of the output cannot be vouched for: a part is missing that
    /// holds no silence, or something was found that is not known to keep it
    /// ([`keeps_the_length`]).
    in_doubt: bool,
    /// The output ends where the stream changed.
    ends_there: bool,
}

/// The samples at the end of an output of JOC objects that are reconstructed
/// with silence after the end of the stream (docs/joc.md): the delay of the
/// filter banks and of the operator on the lowest subband. An operator given
/// with `--joc-low-fir` has a delay of its own.
pub const JOC_TAIL: u64 = {
    use oadec_joc::{qmf, quadrature};
    (qmf::DELAY + quadrature::LOW_DELAY * qmf::BANDS) as u64
};

/// Whether the finding `what` leaves the output as long as the programme:
/// what it counts is in the output, as damaged samples or as silence of the
/// same length, or is no part of the length. One that is not named here puts
/// the length in doubt: so does what a unit left out or repeated shows in the
/// ones after it, a gap filled with silence, whose length the clock gives only
/// modulo 65 536 samples and which says nothing of another gap, and an access
/// unit that was concealed, which can be the last and shorter than the silence
/// for it.
fn keeps_the_length(what: &str) -> bool {
    const KEEPS: &[&str] = &[
        // of the whole stream, whose own findings are noted beside it
        "stream `oadec verify` calls non-conformant",
        // the units after one are counted as skipped where it lost the stream
        "major sync CRC failures",
        "substream segment problems",
        "segment parity or CRC failures",
        "samples clipped to 24 bits",
        "extra-data header parity failures",
        "truncated extra-data blocks",
        "Evolution parity failures",
        "extra-data blocks with non-zero padding",
        "Evolution container errors",
        "metadata payload errors",
        "CRC failures",
        "E-AC-3 syncframes concealed after CRC failure",
        "E-AC-3 syncframes concealed whose header does not read",
        "Object Audio Metadata payloads failed to parse",
        "Object Audio Metadata payloads the programme cannot take",
        "JOC payloads failed to parse",
        "JOC payloads with a reserved joc_ext_config_idx",
        "JOC payloads with a reserved joc_ext_config_idx, not used",
        "JOC payloads whose declared size was wrong",
        crate::eac3::JOC_MISSING,
        crate::eac3::BROKEN_CONTAINERS,
        "frames whose skip fields held no EMDF container that opens",
        "frames whose EMDF container did not open, matrices held from the previous frame",
        "EMDF containers whose length ends inside their protection block",
        "unreadable channel maps",
        "channels past the sixteen a programme may carry",
    ];
    KEEPS.contains(&what)
        || what.starts_with("frames of dependent substream ")
        || what.starts_with("CRC failures in dependent substream ")
}
/// The finding of gaps whose length nothing settles.
const UNFILLED: &str = "gaps left unfilled";
/// How the finding of an output that stops at a change of the stream ends.
const ENDS_THERE: &str = "; the output ends there";

impl Findings {
    /// Records `what` when `count` is not zero.
    pub fn note(&mut self, count: u64, what: &str) {
        if count > 0 {
            self.in_doubt |= !keeps_the_length(what);
            self.ends_there |= what.ends_with(ENDS_THERE);
            self.note_in_place(count, what);
        }
    }

    /// [`Findings::note`] of what is known to leave the output as long as the
    /// programme.
    pub fn note_in_place(&mut self, count: u64, what: &str) {
        if count > 0 {
            self.entries.push(format!("{count} {what}"));
        }
    }

    /// Records the first problem the pass described, if any.
    pub fn first_problem(&mut self, problem: Option<&str>) {
        if self.first.is_none() {
            self.first = problem.map(ToString::to_string);
        }
    }

    /// Records whether the output was written with a declared loss.
    pub fn note_losses(&mut self, losses: &LossLedger) {
        self.lossy = losses.declared_loss();
    }

    /// Records a part of the programme the stream does not hold. It changes
    /// neither the verdict nor the exit code, and [`Delivery`] answers for
    /// it.
    pub fn miss(&mut self, missing: Missing) {
        self.missing_count = self.missing_count.saturating_add(1);
        self.in_doubt |= !missing.filled;
        if self.missing.len() < MISSING_LISTED {
            self.missing.push(missing);
        }
    }

    /// The same of `more` parts behind the first [`MISSING_LISTED`], whose
    /// places were not kept. All of them are `filled`, or one at least is not.
    pub(crate) fn miss_more(&mut self, more: u64, filled: bool) {
        self.missing_count = self.missing_count.saturating_add(more);
        self.in_doubt |= more > 0 && !filled;
    }

    /// Records the stretches of the output that rest on access units which are
    /// missing. What was muted of them is a fault; that they are there is
    /// said, and changes neither the verdict nor the exit code.
    pub fn suspect(&mut self, places: &SuspectList) {
        self.suspect = places.clone();
        self.in_doubt |= !places.is_sound();
        self.note_in_place(places.muted(), "samples muted in bursts after a loss");
    }

    /// The first missing parts, in the order they were recorded.
    #[must_use]
    pub fn missing(&self) -> &[Missing] {
        &self.missing
    }

    /// How many parts are missing, those listed and the others.
    #[must_use]
    pub const fn missing_count(&self) -> u64 {
        self.missing_count
    }

    /// What the verdict rests on, as `integrity:` lists it: a count and
    /// what was counted, one entry a kind of fault.
    #[must_use]
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// The first problem the pass described, if any.
    #[must_use]
    pub fn first(&self) -> Option<&str> {
        self.first.as_deref()
    }

    /// Whether the decode is trustworthy.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.entries.is_empty()
    }

    /// Says the verdict to `err` and returns whether it was clean, for the
    /// delivery paths that have no loss ledger (PCM, WAV, CAF, `compare`).
    ///
    /// # Errors
    /// What writing to `err` gives.
    pub fn report_clean(&self, err: &mut dyn Write) -> io::Result<bool> {
        Ok(self.report(err)? == Verdict::Clean)
    }

    /// Says the verdict to `err`, which is stderr for a command, and returns
    /// it.
    ///
    /// # Errors
    /// What writing to `err` gives.
    pub fn report(&self, err: &mut dyn Write) -> io::Result<Verdict> {
        self.print(err)?;
        Ok(self.verdict())
    }

    /// The verdict, with nothing said.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        if !self.is_clean() {
            Verdict::Faulty
        } else if self.lossy {
            Verdict::Lossy
        } else {
            Verdict::Clean
        }
    }

    /// Says to `err` what the verdict rests on.
    ///
    /// Nothing is said of a clean decode: a clean run should be quiet.
    ///
    /// # Errors
    /// What writing to `err` gives.
    pub fn print(&self, err: &mut dyn Write) -> io::Result<()> {
        self.suspect.print(err)?;
        crate::missing::print(&self.missing, self.missing_count, err)?;
        if self.missing_count > 0 {
            writeln!(err, "{MISSING_PLACE}")?;
        }
        if self.lossy {
            writeln!(
                err,
                "the output was written and does not carry the whole programme; see the lines above"
            )?;
        }
        if self.is_clean() {
            return Ok(());
        }
        writeln!(err, "integrity: {}", self.entries.join(", "))?;
        if let Some(first) = &self.first {
            writeln!(err, "first problem: {first}")?;
        }
        writeln!(
            err,
            "the output was written and is not trustworthy; `oadec verify` reports the same faults"
        )
    }
}

/// The state of the output of a run, the one field a program that reads a
/// report has to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeliveryStatus {
    /// The output goes to the end of the programme and nothing is wrong with
    /// it. A loss the run declared is none of that ([`Verdict::Lossy`]).
    Complete,
    /// The output goes to the end of the programme, and a part of it is
    /// concealed, damaged or missing.
    Damaged,
    /// The output is a part of the programme, or does not have its name.
    Partial,
    /// There is no output.
    Failed,
}

impl DeliveryStatus {
    /// The name a report gives it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Damaged => "damaged",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

/// Why an output is partial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// What the record of its files says.
    Cut(Cut),
    /// The receiver closed standard output.
    ReceiverClosed,
    /// Another member of the run has no output.
    Member,
}

impl Reason {
    /// The name a report gives it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cut(Cut::Input) => "input_cut",
            Self::Cut(Cut::Layout) => "layout_change",
            Self::Cut(Cut::Decode) => "decode_stopped",
            Self::Cut(Cut::Held) => "name_held",
            Self::ReceiverClosed => "receiver_closed",
            Self::Member => "member_failed",
        }
    }
}

/// A file of an output, or standard output, `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFile {
    /// The name asked for.
    pub asked: PathBuf,
    /// The name it has.
    pub path: PathBuf,
    /// Why it is not at the name asked for; `None` where it is, and for what
    /// has one name, standard output or a device.
    pub partial: Option<Reason>,
}

impl From<&Delivered> for OutputFile {
    fn from(file: &Delivered) -> Self {
        Self {
            asked: file.asked.clone(),
            path: file.path.clone(),
            partial: file.partial.map(Reason::Cut),
        }
    }
}

/// An output once it is closed: the files that hold the same stretch of the
/// programme.
#[derive(Debug, Clone, Default)]
pub struct WrittenOutput {
    pub files: Vec<OutputFile>,
    /// Samples per channel.
    pub samples: u64,
    pub rate: u32,
    /// Why it is not the whole of the programme, where it is known to be not.
    pub cut: Option<Reason>,
}

/// What is known of the output of one member of a run, or of a run that has
/// one.
#[derive(Debug, Clone, Default)]
struct Kept {
    /// In the order of the programme, one after another.
    outputs: Vec<WrittenOutput>,
    /// What the decode found, once it came to its end.
    findings: Option<Findings>,
    flushed_tail: Option<u64>,
    dropped_delay: u64,
}

#[derive(Debug, Default)]
struct Records {
    members: BTreeMap<Option<u8>, Kept>,
    /// A fault that no member answers for.
    fault: bool,
}

/// The record of what a run delivers. The outputs of its input write to it as
/// they are closed ([`OutputGuard::record`](crate::output::OutputGuard)), and
/// whatever reports the run reads it, a run that fails too. A clone is the
/// same record.
#[derive(Debug, Clone, Default)]
pub struct Record(Arc<Mutex<Records>>);

impl Record {
    fn records(&self) -> MutexGuard<'_, Records> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Announces a member, which has failed until an output of it is written.
    pub fn member(&self, id: u8) {
        self.records().members.entry(Some(id)).or_default();
    }

    /// An output of `member` is closed.
    pub fn written(&self, member: Option<u8>, output: WrittenOutput) {
        let mut records = self.records();
        let kept = records.members.entry(member).or_default();
        kept.outputs.push(output);
    }

    /// Whether an output was written.
    #[must_use]
    pub fn has_output(&self) -> bool {
        let records = self.records();
        records
            .members
            .values()
            .any(|kept| !kept.outputs.is_empty())
    }

    /// The decode of `member` came to its end and found `findings`. Without
    /// one, those are the findings of every member that has none.
    pub fn found(&self, member: Option<u8>, findings: &Findings) {
        let mut records = self.records();
        if member.is_none() && !records.members.is_empty() {
            for kept in records.members.values_mut() {
                kept.findings.get_or_insert_with(|| findings.clone());
            }
        } else {
            records.members.entry(member).or_default().findings = Some(findings.clone());
        }
    }

    /// The decode came to its end with `verdict`, and that is all that is told
    /// of what it found: a faulty output is then not vouched to be as long as
    /// the programme.
    pub fn judged(&self, verdict: Verdict) {
        let mut findings = Findings::default();
        if verdict == Verdict::Faulty {
            findings.note(1, UNFILLED);
        }
        self.found(None, &findings);
    }

    /// The stream has a fault that no member of the run answers for.
    pub fn fault(&self) {
        self.records().fault = true;
    }

    /// The last `samples` of the output were made with silence after the end
    /// of the stream.
    pub fn flushed_tail(&self, samples: u64) {
        let mut records = self.records();
        records.members.entry(None).or_default().flushed_tail = Some(samples);
    }

    /// `samples` samples of the decoder's delay were left out of the output of
    /// `member`, as was asked.
    pub fn dropped_delay(&self, member: Option<u8>, samples: u64) {
        if samples > 0 {
            let mut records = self.records();
            records.members.entry(member).or_default().dropped_delay = samples;
        }
    }

    /// What is missing from each member: the first parts, and how many there
    /// are.
    #[must_use]
    pub fn missing(&self) -> Vec<(Option<u8>, Vec<Missing>, u64)> {
        let records = self.records();
        let members = records.members.iter().filter_map(|(id, kept)| {
            let findings = kept.findings.as_ref()?;
            let count = findings.missing_count();
            (count > 0).then(|| (*id, findings.missing().to_vec(), count))
        });
        members.collect()
    }

    /// The stretches of each member that rest on access units which are
    /// missing.
    #[must_use]
    pub fn suspect(&self) -> Vec<(Option<u8>, SuspectList)> {
        let records = self.records();
        let members = records.members.iter().filter_map(|(id, kept)| {
            let places = &kept.findings.as_ref()?.suspect;
            (places.count() > 0).then(|| (*id, places.clone()))
        });
        members.collect()
    }

    /// What the decode of each member found wrong with it, as
    /// [`Findings::entries`] has it.
    #[must_use]
    pub fn wrong(&self) -> Vec<(Option<u8>, Vec<String>)> {
        let records = self.records();
        let members = records.members.iter().filter_map(|(id, kept)| {
            let entries = kept.findings.as_ref()?.entries();
            (!entries.is_empty()).then(|| (*id, entries.to_vec()))
        });
        members.collect()
    }

    /// The delivery of one member.
    #[must_use]
    pub fn delivery_of(&self, id: u8) -> Delivery {
        let records = self.records();
        let kept = records.members.get(&Some(id));
        kept.map_or_else(Delivery::failed, Delivery::of)
    }

    /// The delivery of the run: that of its one output, or of its members
    /// together. A member that has none leaves the others a part of what was
    /// asked for.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        let records = self.records();
        let mut members = records.members.values().map(Delivery::of);
        let Some(first) = members.next() else {
            return Delivery::failed();
        };
        let mut all = members.fold(first, Delivery::beside);
        if all.status == DeliveryStatus::Failed && !all.files.is_empty() {
            (all.status, all.reason) = (DeliveryStatus::Partial, Some(Reason::Member));
        }
        if records.members.keys().any(Option::is_some) {
            all.missing.clear();
            all.suspect = SuspectList::default();
        }
        if records.fault {
            all.status = all.status.max(DeliveryStatus::Damaged);
            all.exact = false;
        }
        all
    }
}

/// What a run delivered, as every report says it: the one place that decides
/// it. It follows from the record of the files ([`Delivered`]) and from the
/// [`Findings`] of the decode, and changes no exit code.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub status: DeliveryStatus,
    /// Why a partial output is partial.
    pub reason: Option<Reason>,
    pub files: Vec<OutputFile>,
    /// Samples per channel; of several members, those of the longest.
    pub samples: u64,
    pub seconds: f64,
    /// The output is as long as the programme.
    pub exact: bool,
    pub missing_count: u64,
    /// The first missing parts of one output; the members of a run each say
    /// their own.
    pub missing: Vec<Missing>,
    /// The stretches that rest on access units which are missing; the members
    /// of a run each say their own.
    pub suspect: SuspectList,
    pub flushed_tail: Option<u64>,
    /// The samples of the decoder's delay left out, per channel, which
    /// `samples` does not count.
    pub dropped_delay: u64,
}

impl Delivery {
    /// The delivery of a run that has no output.
    #[must_use]
    pub fn failed() -> Self {
        Self::of(&Kept::default())
    }

    fn of(kept: &Kept) -> Self {
        // an output none of whose files is there has no samples
        let there = || kept.outputs.iter().filter(|o| !o.files.is_empty());
        let files: Vec<OutputFile> = kept
            .outputs
            .iter()
            .flat_map(|output| output.files.iter().cloned())
            .collect();
        let findings = kept.findings.as_ref();
        let cut = files
            .iter()
            .find_map(|file| file.partial)
            .or_else(|| kept.outputs.iter().find_map(|output| output.cut))
            .or_else(|| {
                let ends_there = findings.is_some_and(|f| f.ends_there);
                ends_there.then_some(Reason::Cut(Cut::Layout))
            });
        let exact = findings.is_some_and(|f| !f.in_doubt);
        let status = if files.is_empty() {
            DeliveryStatus::Failed
        } else if cut.is_some() {
            DeliveryStatus::Partial
        } else if exact && findings.is_some_and(Findings::is_clean) {
            DeliveryStatus::Complete
        } else {
            DeliveryStatus::Damaged
        };
        Self {
            status,
            reason: cut.filter(|_| status == DeliveryStatus::Partial),
            files,
            samples: there().map(|output| output.samples).sum(),
            // the sum of none is a negative zero, which a report would print
            seconds: there()
                .map(|output| output.samples as f64 / f64::from(output.rate.max(1)))
                .fold(0.0, |sum, seconds| sum + seconds),
            exact: exact && status <= DeliveryStatus::Damaged,
            missing_count: findings.map_or(0, Findings::missing_count),
            missing: findings.map_or_else(Vec::new, |f| f.missing().to_vec()),
            suspect: findings.map_or_else(SuspectList::default, |f| f.suspect.clone()),
            flushed_tail: kept
                .flushed_tail
                .filter(|_| status != DeliveryStatus::Failed),
            dropped_delay: if status == DeliveryStatus::Failed {
                0
            } else {
                kept.dropped_delay
            },
        }
    }

    /// The delivery of two members of a run.
    fn beside(mut self, other: Self) -> Self {
        if other.status > self.status {
            (self.status, self.reason) = (other.status, other.reason);
        }
        if other.seconds > self.seconds {
            (self.samples, self.seconds) = (other.samples, other.seconds);
            self.dropped_delay = other.dropped_delay;
        }
        self.files.extend(other.files);
        self.exact &= other.exact;
        self.missing_count = self.missing_count.saturating_add(other.missing_count);
        self
    }

    /// The `delivery` of a report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|file| {
                json!({
                    "asked": file.asked.to_string_lossy(),
                    "path": file.path.to_string_lossy(),
                    "partial": file.partial.map(Reason::name),
                })
            })
            .collect();
        let missing: Vec<Value> = self.missing.iter().map(Missing::to_json).collect();
        let mut length = json!({
            "samples": self.samples,
            "seconds": self.seconds,
            "exact": self.exact,
            "missing_count": self.missing_count,
            "missing": missing,
        });
        if let Some(samples) = self.flushed_tail {
            length["flushed_tail_samples"] = json!(samples);
        }
        if self.dropped_delay > 0 {
            length["dropped_delay_samples"] = json!(self.dropped_delay);
        }
        let mut delivery = json!({
            "status": self.status.name(),
            "reason": self.reason.map(Reason::name),
            "files": files,
            "length": length,
        });
        if self.suspect.count() > 0 {
            delivery["suspect"] = self.suspect.to_json();
        }
        delivery
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_spatial::LossKind;

    #[test]
    fn a_declared_loss_is_lossy_and_a_fault_wins() {
        let mut f = Findings::default();
        // what a verdict is said with goes where it is sent
        let mut said = Vec::new();
        assert_eq!(f.report(&mut said).unwrap(), Verdict::Clean);
        let mut l = LossLedger::default();
        l.note(LossKind::RampReplaced, 10, 0);
        f.note_losses(&l);
        assert_eq!(
            f.report(&mut said).unwrap(),
            Verdict::Clean,
            "a profile reduction is not a declared loss"
        );
        assert!(said.is_empty(), "a clean run is quiet");
        l.note(LossKind::IsfDropped, 0, 0);
        f.note_losses(&l);
        assert_eq!(f.report(&mut said).unwrap(), Verdict::Lossy);
        assert!(String::from_utf8_lossy(&said).contains("does not carry the whole programme"));
        said.clear();
        f.note(1, "CRC failures");
        assert_eq!(f.report(&mut said).unwrap(), Verdict::Faulty);
        let text = String::from_utf8(said).unwrap();
        assert!(text.contains("integrity: 1 CRC failures"), "{text}");
        assert!(text.contains("is not trustworthy"), "{text}");
        // and the verdict is the same one when nothing is said
        assert_eq!(f.verdict(), Verdict::Faulty);
        assert_eq!(Findings::default().verdict(), Verdict::Clean);
        assert_eq!(Verdict::Clean.exit_code(), 0);
        assert_eq!(Verdict::Lossy.exit_code(), 4);
        assert_eq!(Verdict::Faulty.exit_code(), 7);
        assert_eq!(Verdict::from_clean(true), Verdict::Clean);
        assert_eq!(Verdict::from_clean(false), Verdict::Faulty);
    }

    fn output(samples: u64, partial: Option<Cut>) -> WrittenOutput {
        let path = if partial.is_some() {
            "o.partial.wav"
        } else {
            "o.wav"
        };
        let file = OutputFile {
            asked: "o.wav".into(),
            path: path.into(),
            partial: partial.map(Reason::Cut),
        };
        WrittenOutput {
            files: vec![file],
            samples,
            rate: 48_000,
            cut: None,
        }
    }

    fn noted(what: &[&'static str]) -> Findings {
        let mut findings = Findings::default();
        for what in what {
            findings.note(1, what);
        }
        findings
    }

    fn delivery(output: Option<WrittenOutput>, findings: Option<&Findings>) -> Delivery {
        let record = Record::default();
        if let Some(output) = output {
            record.written(None, output);
        }
        if let Some(findings) = findings {
            record.found(None, findings);
        }
        record.delivery()
    }

    #[test]
    fn r19_p4_the_state_of_an_output_and_whether_its_length_is_exact() {
        use DeliveryStatus::{Complete, Damaged, Failed, Partial};
        let of = |what: &[&'static str]| {
            let d = delivery(Some(output(48_000, None)), Some(&noted(what)));
            (d.status, d.exact, d.reason.map(Reason::name))
        };
        assert_eq!(of(&[]), (Complete, true, None));
        assert_eq!(of(&["CRC failures"]), (Damaged, true, None));
        for doubt in [
            "invalid seamless branches",
            "trailing bytes that formed no access unit",
            "access units concealed with silence",
            "max_bits violations",
            "lossless check failures",
            "mid-stream channel layout changes",
            "sync errors",
            "frames failed to decode",
            "substreams flushed after they stopped supplying frames",
            "substream frames that never came out of their decoder",
            "dependent frames with no independent substream",
            "substream frames repeated within one group",
            "mid-stream sampling frequency changes",
            "of what no one has named yet",
            "resynchronisations",
            "bytes skipped",
            "gaps filled with silence",
            UNFILLED,
        ] {
            assert_eq!(of(&[doubt]), (Damaged, false, None), "{doubt}");
            assert_eq!(of(&["CRC failures", doubt]), (Damaged, false, None));
        }
        for kept in [
            "frames of dependent substream 1 failed to decode",
            "CRC failures in dependent substream 1",
            crate::eac3::HEADERS_LOST,
            // the matrices of the frame before play in the place of the lost
            crate::eac3::JOC_MISSING,
            crate::eac3::BROKEN_CONTAINERS,
        ] {
            assert_eq!(of(&[kept]), (Damaged, true, None), "{kept}");
        }
        let ends = "mid-stream configuration change (channels); the output ends there";
        assert_eq!(of(&[ends]), (Partial, false, Some("layout_change")));

        // a loss the run declares is none of the output's state
        let mut findings = Findings::default();
        let mut losses = LossLedger::default();
        losses.note(LossKind::IsfDropped, 0, 0);
        findings.note_losses(&losses);
        let lossy = delivery(Some(output(1, None)), Some(&findings));
        assert_eq!((lossy.status, lossy.exact), (Complete, true));

        // a decode that did not come to its end vouches for nothing
        let ended = delivery(Some(output(1, None)), None);
        assert_eq!((ended.status, ended.exact), (Damaged, false));
        let none = delivery(None, Some(&noted(&[])));
        assert_eq!((none.status, none.exact), (Failed, false));
        assert_eq!(delivery(None, None).status, Failed);
        assert_eq!(none.to_json()["length"]["seconds"].to_string(), "0.0");
    }

    #[test]
    fn r19_p4_a_partial_output_says_why() {
        for (cut, name) in [
            (Cut::Input, "input_cut"),
            (Cut::Layout, "layout_change"),
            (Cut::Decode, "decode_stopped"),
            (Cut::Held, "name_held"),
        ] {
            let d = delivery(Some(output(24_000, Some(cut))), Some(&noted(&[])));
            let d = d.to_json();
            assert_eq!(d["status"], "partial");
            assert_eq!(d["reason"], name);
            assert_eq!(d["files"][0]["asked"], "o.wav");
            assert_eq!(d["files"][0]["path"], "o.partial.wav");
            assert_eq!(d["files"][0]["partial"], name);
            assert_eq!(d["length"]["seconds"], 0.5);
        }
        // standard output has one name, and is cut all the same
        let closed = WrittenOutput {
            cut: Some(Reason::ReceiverClosed),
            ..output(1, None)
        };
        let d = delivery(Some(closed), None).to_json();
        assert_eq!(d["status"], "partial");
        assert_eq!(d["reason"], "receiver_closed");
        assert!(d["files"][0]["partial"].is_null());
    }

    #[test]
    fn an_output_with_a_suspect_stretch_is_damaged_and_of_no_exact_length() {
        let mut places = SuspectList::default();
        let mut findings = Findings::default();
        findings.suspect(&places);
        let d = delivery(Some(output(9_216, None)), Some(&findings));
        assert_eq!((d.status, d.exact), (DeliveryStatus::Complete, true));

        places.push(crate::burst::Suspect {
            byte_offset: 4_000,
            sample: Some(1_536),
            samples: 40,
            peak: None,
            muted: None,
            sound: false,
        });
        findings.suspect(&places);
        let d = delivery(Some(output(9_216, None)), Some(&findings));
        assert_eq!((d.status, d.exact), (DeliveryStatus::Damaged, false));
    }

    #[test]
    fn r19_p4_a_missing_part_is_in_the_delivery() {
        let part = |samples, filled| Missing {
            byte_offset: 4_000,
            sample: Some(1_536),
            samples,
            filled,
            unfilled: None,
            basis: MissingBasis::JocSequence,
        };
        let mut findings = Findings::default();
        findings.miss(part(Some(1_536), true));
        let d = delivery(Some(output(9_216, None)), Some(&findings));
        assert!(d.exact, "silence of its length stands in its place");
        assert_eq!(d.missing_count, 1);

        findings.miss(part(None, false));
        let d = delivery(Some(output(9_216, None)), Some(&findings));
        assert_eq!((d.status, d.exact), (DeliveryStatus::Damaged, false));
        let length = &d.to_json()["length"];
        assert_eq!(length["missing_count"], 2);
        assert_eq!(length["missing"][0]["samples"], 1_536);
        assert!(length["missing"][1]["samples"].is_null());
        assert!(part(None, false).words().contains("unknown length"));
        assert!(part(Some(7), true).words().contains("7 samples"));
    }

    #[test]
    fn r22_p4_places_past_the_list_are_told_at_once() {
        let part = |filled| Missing {
            byte_offset: 4_000,
            sample: None,
            samples: Some(1_536),
            filled,
            unfilled: None,
            basis: MissingBasis::JocSequence,
        };
        let of = |findings: &Findings| delivery(Some(output(9_216, None)), Some(findings));
        let told = |count: u64, unfilled: Option<u64>| {
            let mut list = crate::missing::MissingList::default();
            (0..count).for_each(|n| list.push(part(unfilled != Some(n))));
            let mut findings = Findings::default();
            list.tell(&mut findings);
            let d = of(&findings);
            (d.missing_count, d.missing.len(), d.exact)
        };
        assert_eq!(told(0, None), (0, 0, true));
        assert_eq!(told(256, None), (256, 256, true));
        assert_eq!(told(257, Some(256)), (257, 256, false));
        assert_eq!(told(300, None), (300, 256, true));
        // more than can be counted
        let mut findings = Findings::default();
        findings.miss(part(true));
        findings.miss_more(u64::MAX, true);
        assert_eq!(findings.missing_count(), u64::MAX);
        findings.miss(part(true));
        assert_eq!(findings.missing_count(), u64::MAX);
        let run = of(&findings).beside(of(&findings));
        assert_eq!((run.missing_count, run.exact), (u64::MAX, true));
    }

    #[test]
    fn r19_p8_a_run_says_what_its_longest_member_left_out() {
        let of = |lengths: [(u64, u64); 2]| {
            let members = lengths.map(|(samples, dropped)| {
                let mut member = delivery(Some(output(samples, None)), Some(&noted(&[])));
                member.dropped_delay = dropped;
                member
            });
            let [first, second] = members;
            let run = first.beside(second);
            (run.samples, run.dropped_delay)
        };
        assert_eq!(of([(1, 0), (2, 256)]), (2, 256));
        assert_eq!(of([(2, 0), (1, 256)]), (2, 0));
    }

    #[test]
    fn r19_p4_the_heaviest_member_speaks_for_a_run() {
        let record = Record::default();
        for id in [0, 1, 2] {
            record.member(id);
        }
        assert_eq!(record.delivery().status, DeliveryStatus::Failed);
        assert!(!record.has_output());
        record.written(Some(0), output(10, None));
        record.written(Some(1), output(30, Some(Cut::Input)));
        record.written(Some(2), output(20, None));
        assert!(record.has_output());
        record.found(Some(0), &noted(&["CRC failures"]));
        record.found(None, &Findings::default());
        assert_eq!(record.delivery_of(0).status, DeliveryStatus::Damaged);
        assert_eq!(record.delivery_of(1).status, DeliveryStatus::Partial);
        assert_eq!(record.delivery_of(2).status, DeliveryStatus::Complete);
        assert_eq!(record.delivery_of(3).status, DeliveryStatus::Failed);
        let all = record.delivery();
        assert_eq!(all.status, DeliveryStatus::Partial);
        assert_eq!(all.reason.map(Reason::name), Some("input_cut"));
        assert_eq!((all.files.len(), all.samples), (3, 30));

        // a member without an output leaves the others a part of the run
        record.member(3);
        let all = record.delivery();
        assert_eq!(all.status, DeliveryStatus::Partial);
        assert_eq!(all.reason.map(Reason::name), Some("member_failed"));
        assert_eq!((all.files.len(), all.exact), (3, false));

        // the parts missing are with the member, though it is the only one
        let record = Record::default();
        record.written(Some(0), output(10, None));
        let mut findings = Findings::default();
        findings.miss(Missing {
            byte_offset: 0,
            sample: None,
            samples: None,
            filled: false,
            unfilled: None,
            basis: MissingBasis::SkippedBytes,
        });
        record.found(Some(0), &findings);
        assert_eq!(record.delivery_of(0).missing.len(), 1);
        let all = record.delivery();
        assert_eq!((all.missing.len(), all.missing_count), (0, 1));

        // what no member answers for is told of the run alone
        let record = Record::default();
        record.written(Some(0), output(10, None));
        record.found(Some(0), &Findings::default());
        record.fault();
        assert_eq!(record.delivery_of(0).status, DeliveryStatus::Complete);
        let all = record.delivery();
        assert_eq!((all.status, all.exact), (DeliveryStatus::Damaged, false));
    }

    #[test]
    fn r19_p4_parts_follow_one_another_and_members_do_not() {
        let record = Record::default();
        record.written(None, output(10, None));
        record.written(None, output(30, None));
        record.found(None, &Findings::default());
        assert_eq!(record.delivery().samples, 40);

        let record = Record::default();
        record.written(Some(0), output(10, None));
        record.written(Some(1), output(30, None));
        record.judged(Verdict::Clean);
        let both = record.delivery();
        assert_eq!((both.samples, both.files.len()), (30, 2));
        assert_eq!(both.status, DeliveryStatus::Complete);

        // of a fault that is only a verdict, the length is not vouched for
        let record = Record::default();
        record.written(None, output(10, None));
        record.judged(Verdict::Faulty);
        let judged = record.delivery();
        assert_eq!(
            (judged.status, judged.exact),
            (DeliveryStatus::Damaged, false)
        );
    }
}
