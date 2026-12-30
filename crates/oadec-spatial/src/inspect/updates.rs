//! The events of a DAMF set as typed updates, for a reader that wants what
//! they say and not whether they are right. What does not read is refused:
//! what a set with a fault means is a guess, and [`super::check`] names the
//! fault.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;

use super::{
    CheckError, Class, Finding, Format, MAX_METADATA, Report, audio, damf, quoted, reading,
    too_many, unsupported,
};
use damf::Value;

/// The elements of a DAMF set, by the ids of its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elements {
    /// Bed channels with their names, in the order of the header.
    pub bed: Vec<(u32, String)>,
    /// Objects, in the order of the header.
    pub objects: Vec<u32>,
}

/// What a DAMF set says beside its events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub elements: Elements,
    /// The sample rate the events count in.
    pub sample_rate: u32,
    /// Samples of a column of the audio; `None` for a set without its audio.
    pub samples: Option<u64>,
}

/// One event: the fields it gives a value, and none of the others.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Update {
    pub id: u32,
    pub sample: u64,
    pub active: Option<bool>,
    pub pos: Option<[f64; 3]>,
    /// In dB, negative infinity for `-inf`.
    pub gain: Option<f64>,
    pub size: Option<f64>,
    /// `rampLength`, in samples.
    pub ramp: Option<u32>,
}

/// Whether a file that starts with `head` can be the `.atmos` file of a DAMF
/// set: it is text, which the start of no stream is.
#[must_use]
pub fn is_text(head: &[u8]) -> bool {
    let whole = match std::str::from_utf8(head) {
        Ok(_) => true,
        // cut inside a character
        Err(e) => e.error_len().is_none(),
    };
    let control = |b: &u8| *b < b' ' && !b"\t\r\n".contains(b);
    whole && !head.is_empty() && !head.iter().any(control)
}

fn fault(finding: &Finding) -> CheckError {
    let line = finding
        .line
        .map_or_else(String::new, |n| format!(" line {n}"));
    unsupported(format!(
        "{}{line}: {}; `oadec master-check` lists what is wrong with a set",
        finding.part, finding.message
    ))
}

fn at(part: &'static str, line: u64, message: String) -> CheckError {
    let mut finding = Finding::new(super::Rule::Value, part, message);
    finding.line = Some(line);
    fault(&finding)
}

/// Reads the set whose `.atmos` file is `path`, and gives each event to
/// `take` in the order of the file, which need not be that of time.
///
/// # Errors
/// Where a file cannot be read or is no DAMF set, where a line, an id or a
/// value does not read, and what `take` gives.
pub fn updates(
    path: &Path,
    mut take: impl FnMut(&Elements, Update) -> Result<(), CheckError>,
) -> Result<Set, CheckError> {
    let (header, mut metadata, audio) = super::open_set(super::open(path)?, path)?;
    if let Some(bad) = header.bad.listed.first() {
        return Err(fault(bad));
    }
    let elements = header.elements()?;
    let known: BTreeSet<u32> = elements.bed.iter().map(|(id, _)| *id).collect();
    let known: BTreeSet<u32> = known
        .union(&elements.objects.iter().copied().collect())
        .copied()
        .collect();
    let mut report = Report::new(Format::Damf);
    let samples = match audio {
        Some(mut file) => audio::read_caf(&mut file, &mut report)?.map(|s| s.frames),
        None => None,
    };
    let errors = |f: &&Finding| f.rule.class() == Class::Error;
    if let Some(bad) = report.listed().iter().find(errors) {
        return Err(fault(bad));
    }
    if audio::length(&mut metadata).map_err(reading("metadata"))? > MAX_METADATA {
        return Err(too_many("bytes of the metadata", MAX_METADATA));
    }
    let bad = std::cell::RefCell::new(None);
    let rate = damf::events(
        metadata,
        |finding| {
            bad.borrow_mut().get_or_insert(finding);
        },
        |event| {
            if let Some(bad) = bad.borrow().as_ref() {
                return Err(fault(bad));
            }
            let update = event.update()?;
            if !known.contains(&update.id) {
                let message = format!("the header has no element of the ID {}", update.id);
                return Err(at("metadata", event.line, message));
            }
            take(&elements, update)
        },
    )?;
    if let Some(bad) = bad.borrow().as_ref() {
        return Err(fault(bad));
    }
    let said = rate.as_ref().and_then(|(_, rate)| rate.parse::<u32>().ok());
    let sample_rate = said.filter(|rate| *rate > 0).ok_or_else(|| {
        let (line, text) = rate.map_or((1, "missing".into()), |(line, rate)| (line, quoted(&rate)));
        at(
            "metadata",
            line,
            format!("sampleRate is {text}, which is no rate"),
        )
    })?;
    if let Some(audio) = report.sample_rate.filter(|audio| *audio != sample_rate) {
        return Err(unsupported(format!(
            "the events count at {sample_rate} Hz and the audio is at {audio} Hz"
        )));
    }
    Ok(Set {
        elements,
        sample_rate,
        samples,
    })
}

impl damf::Header {
    /// The elements it lists, each with an id of its own.
    fn elements(&self) -> Result<Elements, CheckError> {
        let mut seen = BTreeSet::new();
        let mut id_of = |listed: &damf::Listed| {
            let text = listed.id.as_deref().unwrap_or_default();
            let id = text.parse::<u32>().map_err(|_| {
                at(
                    "atmos",
                    listed.line,
                    format!("the ID {} is no number", quoted(text)),
                )
            })?;
            if !seen.insert(id) {
                return Err(at(
                    "atmos",
                    listed.line,
                    format!("a second element of the ID {id}"),
                ));
            }
            Ok(id)
        };
        let named = |listed: &damf::Listed| listed.channel.clone().unwrap_or_default();
        Ok(Elements {
            bed: (self.beds.iter().flatten())
                .map(|listed| Ok((id_of(listed)?, named(listed))))
                .collect::<Result<_, _>>()?,
            objects: self.objects.iter().map(id_of).collect::<Result<_, _>>()?,
        })
    }
}

impl damf::Event {
    fn update(&self) -> Result<Update, CheckError> {
        let bad = |field: &str, value: &dyn std::fmt::Display| {
            let message = format!("{field} is {value}, which it does not take");
            at("metadata", self.line, message)
        };
        let whole = |field: &str, text: &Option<String>| {
            let text = text.as_deref().unwrap_or("missing");
            text.parse::<u64>().map_err(|_| bad(field, &quoted(text)))
        };
        let id = whole("ID", &self.id)?;
        let mut update = Update {
            id: u32::try_from(id).map_err(|_| bad("ID", &id))?,
            sample: whole("samplePos", &self.sample)?,
            ..Update::default()
        };
        for (key, value) in &self.fields {
            if !value.fits(key) {
                return Err(bad(key, value));
            }
            match (&**key, value) {
                ("active", Value::Word(word)) => update.active = Some(word == "true"),
                ("pos", Value::List(p)) => update.pos = Some([p[0], p[1], p[2]]),
                ("gain", Value::Number(db)) => update.gain = Some(*db),
                ("gain", _) => update.gain = Some(f64::NEG_INFINITY),
                ("size", Value::Number(size)) => update.size = Some(*size),
                ("rampLength", Value::Number(n)) => {
                    // whole and not negative
                    let ramp = (*n <= f64::from(u32::MAX)).then_some(*n as u32);
                    update.ramp = Some(ramp.ok_or_else(|| bad(key, value))?);
                }
                _ => {}
            }
        }
        if let Some((key, old, new)) = &self.twice {
            let key: &Cow<str> = key;
            let message = format!("{} is both {old} and {new} in one event", quoted(key));
            return Err(at("metadata", self.line, message));
        }
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SET: &str = "\
version: 0.5.1
presentations:
  - type: home
    metadata: s.atmos.metadata
    audio: s.atmos.audio
    bedInstances:
      - channels:
          - channel: LFE
            ID: 3
    objects:
      - ID: 10
";
    const EVENTS: &str = "\
sampleRate: 48000
events:
  - ID: 10
    samplePos: 0
    active: true
    pos: [-0.5, 1, 0]
    gain: -inf
    size: 0.25
    rampLength: 32
  - ID: 3
    samplePos: 40
    gain: -3
";

    /// What `updates` makes of a set of these two texts, without audio.
    fn read(name: &str, set: &str, events: &str) -> Result<(Set, Vec<Update>), CheckError> {
        let dir = std::env::temp_dir().join(format!("oadec-updates-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s.atmos"), set).unwrap();
        std::fs::write(dir.join("s.atmos.metadata"), events).unwrap();
        let mut all = Vec::new();
        let read = updates(&dir.join("s.atmos"), |elements, update| {
            assert_eq!(elements.objects, [10]);
            all.push(update);
            Ok(())
        });
        std::fs::remove_dir_all(&dir).unwrap();
        read.map(|set| (set, all))
    }

    #[test]
    fn r21_p6_updates_are_the_values_of_the_file() {
        let (set, all) = read("values", SET, EVENTS).unwrap();
        assert_eq!(set.elements.bed, [(3, "LFE".to_owned())]);
        assert_eq!((set.sample_rate, set.samples), (48_000, None));
        let first = Update {
            id: 10,
            sample: 0,
            active: Some(true),
            pos: Some([-0.5, 1.0, 0.0]),
            gain: Some(f64::NEG_INFINITY),
            size: Some(0.25),
            ramp: Some(32),
        };
        let second = Update {
            id: 3,
            sample: 40,
            gain: Some(-3.0),
            ..Update::default()
        };
        assert_eq!(all, [first, second]);
    }

    /// What a value is taken from is never a guess: each of these is one
    /// that a reader could take in two ways, or not at all.
    #[test]
    fn r21_p6_a_set_that_cannot_be_read_for_certain_is_refused() {
        let wrong = [
            ("rate", "sampleRate: 48000\n", ""),
            ("rate-none", "sampleRate: 48000", "sampleRate: 0"),
            ("rate-word", "sampleRate: 48000", "sampleRate: fast"),
            ("position", "pos: [-0.5, 1, 0]", "pos: [-0.5, 1]"),
            ("gain", "gain: -3", "gain: loud"),
            ("no-sample", "    samplePos: 40\n", ""),
            ("twice", "    gain: -3\n", "    gain: -3\n    gain: -4\n"),
            ("line", "    gain: -3\n", "    gain\n"),
            ("id", "ID: 3", "ID: 4"),
        ];
        for (name, from, to) in wrong {
            assert_eq!(EVENTS.matches(from).count(), 1, "{name}");
            let read = read(name, SET, &EVENTS.replace(from, to));
            assert!(
                matches!(read, Err(CheckError::Unsupported(_))),
                "{name}: {read:?}"
            );
        }
        let twice = SET.replace("      - ID: 10\n", "      - ID: 10\n      - ID: 10\n");
        assert!(matches!(
            read("ids", &twice, EVENTS),
            Err(CheckError::Unsupported(_))
        ));
    }

    #[test]
    fn r21_p6_a_text_is_told_from_a_stream() {
        assert!(is_text(SET.as_bytes()));
        assert!(is_text(b"\xef\xbb\xbfversion: 0.5.1\r\n"));
        assert!(!is_text(b""));
        assert!(!is_text(&[0x0b, 0x77, 0x04, 0x00]));
        assert!(!is_text(&[0xf0, 0x80, 0x00, 0x00, 0xf8, 0x72, 0x6f, 0xba]));
        assert!(!is_text(&[0x1a, 0x45, 0xdf, 0xa3]));
    }
}
