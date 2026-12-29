//! `decode --fill-missing`: which of the places [`crate::missing`] tells are
//! filled with silence.
//!
//! The length a report gives is the shortest one the counter or the clock
//! allows. That is enough to tell of a place and not to move everything after
//! it, so a place is filled only where something else in the stream bears the
//! length out: in a TrueHD stream the distance between restart headers
//! ([`Restarts`]), and in an E-AC-3 stream the JOC payloads on either side
//! ([`Filler`]). Any other place is left as it is, and why is said. See
//! `docs/truehd.md`, *Filling what is missing*.

use oadec_eac3::ProgramFrame;
use oadec_emdf::joc::JocHeader;

use crate::eac3_objects::{joc_place, joc_place_at_a_glance};
use crate::integrity::Missing;
use crate::missing::{JocCounter, JocSeq};

/// The most frame groups the counter of an E-AC-3 stream says are missing in
/// one place, half a turn of it.
const GROUPS: u64 = 511;
/// The most access units there are from one restart header to the next.
const UNITS: u64 = 128;

/// Why a place is left as it is: its length is not known to begin with.
pub(crate) const NOT_KNOWN: &str = "its length is not known";
const PAST_A_RESTART: &str =
    "a restart header may be missing with it, and a seamless branch may have been there";
const NOT_BORNE_OUT: &str = "no frame right after it bears the counter out";
const UNSTEADY: &str = "the counter did not follow on right before it either";
const DAMAGED: &str = "a frame beside it fails its checksum or does not decode";
const ANOTHER: &str = "the programme changes beside it";
const UNREAD: &str = "a payload beside it does not read";
const APART: &str = "frames of another programme or other bytes lie there";
const TOO_MUCH: &str = "there would be more silence than sound";

/// The silence put into a decode, held to what was read of the stream.
///
/// What says how much is missing is a number in the stream, so that a few
/// bytes could ask for hours. All the silence together is never longer than
/// what was read before it and the longest place there can be. The programmes
/// of one decode have one between them.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Budget {
    read: u64,
    silence: u64,
}

impl Budget {
    /// Takes `length` more of silence if there is room, where one place has
    /// `most` at the most.
    fn take(&mut self, length: u64, most: u64) -> bool {
        let silence = self.silence.saturating_add(length);
        let room = silence <= self.read.saturating_add(most);
        if room {
            self.silence = silence;
        }
        room
    }
}

/// The distance between the restart headers of a TrueHD presentation, which
/// says whether another one was lost between two of them.
///
/// A seamless branch is at a restart header and nowhere else. So where the
/// access units read since the last header and the ones the clock misses come
/// to the distance the headers before them had, none of the missing ones held
/// a header, and no branch has a part in what the clock says.
#[derive(Debug, Default, Clone)]
pub(crate) struct Restarts {
    /// Access units since the last header, its own among them.
    units: u64,
    /// One of them was concealed.
    damaged: bool,
    /// The access units from one header to the next, where they were last
    /// all there; none where a branch came after them, or more than there
    /// can be.
    distance: Option<u64>,
    /// In access units.
    budget: Budget,
}

impl Restarts {
    /// The configuration changes, and the distance with it.
    pub(crate) fn change(&mut self) {
        *self = Self {
            budget: self.budget,
            ..Self::default()
        };
    }

    /// Takes an access unit; `restart` is how far the output timing of its
    /// restart header is from the one expected, if it has one, `missing` the
    /// units that are missing before it, if any are. Says why those are not
    /// to be filled.
    pub(crate) fn unit(
        &mut self,
        restart: Option<u16>,
        damaged: bool,
        missing: Option<u64>,
    ) -> Result<(), &'static str> {
        let mut borne_out = Ok(());
        if let Some(delta) = restart {
            if let Some(n) = missing {
                if damaged || self.distance != Some(self.units + n) {
                    borne_out = Err(PAST_A_RESTART);
                } else if !self.budget.take(n, UNITS) {
                    borne_out = Err(TOO_MUCH);
                }
            } else if delta != 0 {
                // a branch, whose stream has distances of its own
                self.distance = None;
            } else if !self.damaged {
                self.distance = Some(self.units).filter(|&units| units <= UNITS);
            }
            self.units = 0;
            self.damaged = false;
        }
        self.budget.read += 1;
        self.units += 1;
        self.damaged |= damaged;
        borne_out
    }
}

/// What was made of a place before a frame group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fill {
    /// This many frame groups of silence go before the group, which its
    /// `leading_silence` has.
    Filled(u64),
    /// Nothing does, and why.
    Left(&'static str),
}

/// What a frame group says of its place in its programme.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    /// The bytes it lies between; where it ends is not known of a group with
    /// a frame that did not decode.
    start: u64,
    end: Option<u64>,
    /// The counters of its JOC payloads, as [`joc_place_at_a_glance`] has
    /// them.
    seq: JocSeq,
    /// The skip fields they are in.
    payloads: Vec<Vec<u8>>,
    /// Its checksums hold, and every frame of it decodes.
    sound: bool,
    /// Its channels are not those of the programme.
    changed: bool,
    /// What is the same all through one programme, the coded channel each of
    /// its channels is taken from among it.
    programme: (Option<JocHeader>, u32, usize, Vec<(usize, usize)>, u8),
}

impl Place {
    /// The decode reads the same in its payloads.
    fn reads(&self) -> bool {
        joc_place(&self.payloads) == (self.seq, self.programme.0)
    }

    fn of(frame: &ProgramFrame) -> Self {
        let payloads = frame.metadata_skip_fields().to_vec();
        let (seq, header) = joc_place_at_a_glance(&payloads);
        let core = frame.core();
        let whole = frame.undecoded_dependents == 0;
        let parts = frame.parts.iter();
        let bytes: usize = parts.map(|part| part.decoded.header.frame_bytes).sum();
        Self {
            start: frame.offset,
            end: whole.then(|| frame.offset + bytes as u64),
            seq,
            payloads,
            sound: whole && frame.parts.iter().all(|part| part.decoded.crc_ok),
            changed: frame.layout_changed,
            programme: (
                header,
                core.header.sample_rate,
                frame.samples(),
                frame.layout.sources.clone(),
                core.bsi.dialnorm,
            ),
        }
    }
}

/// Puts silence where the sequence counter of the JOC payloads shows that
/// frame groups are missing from an E-AC-3 programme.
///
/// A length that [`JocCounter`] does not give is not guessed. One it gives is
/// the shortest reading of the only clock there is, so the counter has to
/// bear itself out as well: it followed on in the group before the place, and
/// it does in the group after it, for which a group behind a place is held
/// back. One group that is out of its order moves nothing then.
#[derive(Debug, Default)]
pub(crate) struct Filler {
    counter: JocCounter,
    /// The last group with a payload.
    before: Option<Place>,
    /// Where the last group ends, with a payload or without.
    end: Option<u64>,
    /// The counter followed on in it.
    steady: bool,
    /// The group behind a place, and the samples missing there.
    held: Option<(ProgramFrame, u64)>,
    /// In samples.
    pub(crate) budget: Budget,
}

/// A frame group on its way out.
pub(crate) type Placed = (ProgramFrame, Option<Fill>);

impl Filler {
    /// Takes the next frame group; those that can go on now, in order.
    pub(crate) fn take(&mut self, frame: ProgramFrame) -> impl Iterator<Item = Placed> + use<> {
        let place = Place::of(&frame);
        self.place(frame, place)
    }

    fn place(&mut self, frame: ProgramFrame, place: Place) -> impl Iterator<Item = Placed> + use<> {
        let lack = self.counter.frame(&frame, place.seq);
        self.budget.read += frame.samples() as u64;
        let touches = self.end == Some(place.start);
        let apart = self.end.is_some() && !touches;
        self.end = place.end;
        let held = self.held.take().map(|(held, samples)| {
            // the last group is the one that is held
            let same = |held: &Place| held.programme == place.programme && !place.changed;
            let goes_on = touches && self.before.as_ref().is_some_and(same);
            let follows = goes_on && lack.is_none() && place.seq.goes_on();
            if !(follows && place.sound && place.reads()) {
                (held, Some(Fill::Left(NOT_BORNE_OUT)))
            } else if self.budget.take(samples, GROUPS * held.samples() as u64) {
                filled(held, samples)
            } else {
                (held, Some(Fill::Left(TOO_MUCH)))
            }
        });
        let left = match (lack, &self.before) {
            (None, _) => None,
            (Some(None), _) if apart => Some(APART),
            (Some(None), _) => Some(NOT_KNOWN),
            (Some(Some(_)), _) if !self.steady => Some(UNSTEADY),
            (Some(Some(_)), Some(before)) if !(before.sound && place.sound) => Some(DAMAGED),
            (Some(Some(_)), Some(before))
                if before.programme != place.programme || before.changed || place.changed =>
            {
                Some(ANOTHER)
            }
            (Some(Some(_)), Some(before)) if !(before.reads() && place.reads()) => Some(UNREAD),
            (Some(Some(_)), _) => None,
        };
        if place.seq.counts() {
            self.steady = lack.is_none();
            self.before = Some(place);
        }
        let now = match (lack, left) {
            (Some(Some(samples)), None) => {
                self.held = Some((frame, samples));
                None
            }
            (_, left) => Some((frame, left.map(Fill::Left))),
        };
        held.into_iter().chain(now)
    }

    /// The stream has ended, or goes on at another sampling frequency, which
    /// is another stream: the group that is held, if one is.
    pub(crate) fn finish(&mut self) -> Option<Placed> {
        let budget = self.budget;
        let (frame, _) = std::mem::replace(
            self,
            Self {
                budget,
                ..Self::default()
            },
        )
        .held?;
        Some((frame, Some(Fill::Left(NOT_BORNE_OUT))))
    }
}

fn filled(mut frame: ProgramFrame, samples: u64) -> Placed {
    let groups = samples / frame.samples() as u64;
    frame.put_silence_before(groups);
    (frame, Some(Fill::Filled(groups)))
}

/// `missing` with what was made of it: `asked` is `None` in a decode that
/// was not to fill, and has no [`Fill`] where nothing counts the frames.
pub(crate) fn settled(mut missing: Missing, asked: Option<Option<Fill>>) -> Missing {
    match asked {
        Some(Some(Fill::Filled(_))) => missing.filled = true,
        Some(Some(Fill::Left(why))) => missing.unfilled = Some(why),
        Some(None) => missing.unfilled = Some(NOT_KNOWN),
        None => {}
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads `units` access units with a restart header at the first, whose
    /// output timing is `delta` off after `missing` units that are not there.
    fn interval(
        restarts: &mut Restarts,
        units: u64,
        delta: u16,
        missing: Option<u64>,
    ) -> Result<(), &'static str> {
        let said = restarts.unit(Some(delta), false, missing);
        for _ in 1..units {
            assert_eq!(restarts.unit(None, false, None), Ok(()));
        }
        said
    }

    #[test]
    fn missing_units_are_borne_out_by_the_distance_between_the_headers() {
        let steady = || {
            let mut restarts = Restarts::default();
            interval(&mut restarts, 8, 0, None).unwrap();
            interval(&mut restarts, 8, 0, None).unwrap();
            restarts
        };
        for (read, missing, filled) in [
            (7, 1, true),
            (1, 7, true),
            // a header went as well, or a branch has a part in it
            (7, 9, false),
            (6, 1, false),
            (8, 1, false),
        ] {
            let mut restarts = steady();
            interval(&mut restarts, read, 0, None).unwrap();
            let said = interval(&mut restarts, 8, 40 * missing as u16, Some(missing));
            assert_eq!(said.is_ok(), filled, "{read} read, {missing} missing");
            // the interval that lacked some is not what the next is held to
            interval(&mut restarts, 6, 0, None).unwrap();
            assert_eq!(interval(&mut restarts, 8, 80, Some(2)), Ok(()));
        }
        // no distance is known before the second header
        let mut restarts = Restarts::default();
        interval(&mut restarts, 7, 0, None).unwrap();
        assert_eq!(interval(&mut restarts, 8, 40, Some(1)), Err(PAST_A_RESTART));
    }

    #[test]
    fn a_distance_holds_for_the_stream_it_was_read_in_and_up_to_the_longest() {
        // 128 units are the most there are between two headers
        for (units, filled) in [(128, true), (129, false)] {
            let mut restarts = Restarts::default();
            interval(&mut restarts, units, 0, None).unwrap();
            interval(&mut restarts, units - 1, 0, None).unwrap();
            let said = interval(&mut restarts, 8, 40, Some(1));
            assert_eq!(said.is_ok(), filled, "{units}");
        }
        // behind a branch the headers may be another distance apart
        let mut restarts = Restarts::default();
        interval(&mut restarts, 8, 0, None).unwrap();
        interval(&mut restarts, 6, 13, None).unwrap();
        let said = interval(&mut restarts, 8, 80, Some(2));
        assert_eq!(said, Err(PAST_A_RESTART));
        // the interval after it is whole, and holds the next
        interval(&mut restarts, 6, 0, None).unwrap();
        assert_eq!(interval(&mut restarts, 8, 80, Some(2)), Ok(()));
    }

    /// One unit an interval is what is left of 128, over and over: the
    /// silence stops at the units read and one place more, a change of the
    /// configuration or not, and goes on once there is sound for it.
    #[test]
    fn the_silence_is_held_to_the_sound() {
        for change in [false, true] {
            let mut restarts = Restarts::default();
            interval(&mut restarts, 128, 0, None).unwrap();
            let mut said = Vec::new();
            for place in 0..5 {
                said.push(interval(&mut restarts, 1, 0, (place > 0).then_some(127)));
            }
            let over = Err(TOO_MUCH);
            assert_eq!(said, [Ok(()), Ok(()), Ok(()), over, over]);
            if change {
                restarts.change();
                assert_eq!(restarts.distance, None);
            }
            // 133 units were read and 254 put in: room for 7 and one a unit
            interval(&mut restarts, 120, 0, None).unwrap();
            interval(&mut restarts, 1, 0, None).unwrap();
            let read = 128 + 5 + 120 + 1;
            assert_eq!(restarts.budget.read, read);
            assert_eq!(restarts.budget.silence, 254);
            assert_eq!(interval(&mut restarts, 1, 0, Some(119)), Ok(()));
        }
    }

    #[test]
    fn the_budget_outlives_a_change_of_the_sampling_frequency() {
        let mut filler = Filler::default();
        assert!(filler.budget.take(511, GROUPS));
        filler.budget.read = 5;
        assert!(filler.finish().is_none());
        assert!(!filler.budget.take(6, GROUPS));
        assert!(filler.budget.take(5, GROUPS));
    }

    #[test]
    fn a_concealed_unit_makes_no_distance_and_its_header_bears_nothing_out() {
        let mut restarts = Restarts::default();
        interval(&mut restarts, 8, 0, None).unwrap();
        // six units, one of them concealed: the distance stays eight
        restarts.unit(Some(0), false, None).unwrap();
        restarts.unit(None, true, None).unwrap();
        for _ in 0..4 {
            restarts.unit(None, false, None).unwrap();
        }
        interval(&mut restarts, 7, 0, None).unwrap();
        let mut spoiled = restarts.clone();
        assert_eq!(restarts.unit(Some(40), false, Some(1)), Ok(()));
        assert_eq!(spoiled.unit(Some(40), true, Some(1)), Err(PAST_A_RESTART));
    }
}
