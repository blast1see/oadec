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

use oadec_spatial::LossLedger;
use serde_json::{Value, json};
use std::io::{self, Write};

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
    /// The entry of a report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "byte_offset": self.byte_offset,
            "sample": self.sample,
            "samples": self.samples,
            "filled": self.filled,
            "basis": self.basis.name(),
        })
    }
}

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
    missing_unfilled: bool,
}

impl Findings {
    /// Records `what` when `count` is not zero.
    pub fn note(&mut self, count: u64, what: &str) {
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
        self.missing_count += 1;
        self.missing_unfilled |= !missing.filled;
        if self.missing.len() < MISSING_LISTED {
            self.missing.push(missing);
        }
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
        crate::missing::print(&self.missing, self.missing_count, err)?;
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
}
