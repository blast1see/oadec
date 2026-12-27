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
use crate::missing::JocCounter;

/// Why a place is left as it is: its length is not known to begin with.
pub(crate) const NOT_KNOWN: &str = "its length is not known";
const PAST_A_RESTART: &str =
    "a restart header may be missing with it, and a seamless branch may have been there";
const NOT_BORNE_OUT: &str = "no frame right after it bears the counter out";
const UNSTEADY: &str = "the counter did not follow on right before it either";
const DAMAGED: &str = "a frame beside it fails its checksum";
const ANOTHER: &str = "the programme is not the same on either side";
const SEVERAL: &str = "a frame beside it has more than one count";
const UNREAD: &str = "a payload beside it does not read";
const TOO_MANY_BYTES: &str = "the bytes skipped there held more frames than the counter misses";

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
    /// all there.
    distance: Option<u64>,
}

impl Restarts {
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
            if missing.is_some_and(|n| damaged || self.distance != Some(self.units + n)) {
                borne_out = Err(PAST_A_RESTART);
            }
            if delta == 0 && !self.damaged {
                self.distance = Some(self.units);
            }
            self.units = 0;
            self.damaged = false;
        }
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
    /// The counters of its first and its last JOC payload, as
    /// [`joc_place_at_a_glance`] has them.
    counters: Option<(u16, u16)>,
    /// The skip fields they are in.
    payloads: Vec<Vec<u8>>,
    /// Where it begins, and the bytes of its syncframes.
    offset: u64,
    bytes: u64,
    /// Its checksums hold.
    sound: bool,
    /// What is the same all through one programme.
    programme: (Option<JocHeader>, u32, usize, usize, u8),
}

impl Place {
    /// It has one counter, so that the counter counts frame groups.
    fn counts_groups(&self) -> bool {
        self.counters.is_some_and(|(first, last)| first == last)
    }

    /// The decode reads the same in its payloads.
    fn reads(&self) -> bool {
        joc_place(&self.payloads) == (self.counters, self.programme.0)
    }

    fn of(frame: &ProgramFrame) -> Self {
        let payloads = frame.metadata_skip_fields().to_vec();
        let (counters, header) = joc_place_at_a_glance(&payloads);
        let core = frame.core();
        Self {
            counters,
            payloads,
            offset: frame.offset,
            bytes: frame
                .parts
                .iter()
                .map(|part| part.decoded.header.frame_bytes as u64)
                .sum(),
            sound: frame.parts.iter().all(|part| part.decoded.crc_ok)
                && frame.undecoded_dependents == 0,
            programme: (
                header,
                core.header.sample_rate,
                frame.samples(),
                frame.channels(),
                core.bsi.dialnorm,
            ),
        }
    }
}

/// Puts silence where the sequence counter of the JOC payloads shows that
/// frame groups are missing from an E-AC-3 programme.
///
/// There is no second clock in the stream, so the counter has to bear itself
/// out: it moves on by no more than half a turn, it followed on in the group
/// before the place, and it follows on in the group after it, for which a
/// group behind a place is held back. One group that is out of its order
/// moves nothing then.
///
/// Bytes that were skipped are a witness of their own. The counter turns, so
/// more groups than it misses may have been in them, and that is held to the
/// size of the groups themselves: not to how far they are from each other,
/// into which bytes skipped earlier have gone.
#[derive(Debug, Default)]
pub(crate) struct Filler {
    counter: JocCounter,
    /// The last group with a payload.
    before: Option<Place>,
    /// The counter followed on in it.
    steady: bool,
    /// Where the last group ends, and the bytes skipped since the last one
    /// with a payload.
    end: u64,
    skipped: u64,
    /// The groups so far and their bytes.
    groups: u64,
    bytes: u64,
    /// The group behind a place, and the groups missing there.
    held: Option<(ProgramFrame, u64)>,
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
        let lack = self.counter.group(place.offset, place.counters);
        if self.groups > 0 {
            self.skipped += place.offset.saturating_sub(self.end);
        }
        self.end = place.offset + place.bytes;
        self.groups += 1;
        self.bytes += place.bytes;
        let held = self.held.take().map(|(held, groups)| {
            let begins = place.counters.is_some_and(|(first, _)| first == 0);
            let follows = lack.is_none() && place.counts_groups() && !begins;
            if follows && place.sound && place.reads() {
                filled(held, groups)
            } else {
                (held, Some(Fill::Left(NOT_BORNE_OUT)))
            }
        });
        let left = match (lack, &self.before) {
            (None, _) => None,
            (Some(None), _) => Some(NOT_KNOWN),
            (Some(Some(_)), _) if !self.steady => Some(UNSTEADY),
            (Some(Some(_)), Some(before)) if !(before.sound && place.sound) => Some(DAMAGED),
            (Some(Some(_)), Some(before)) if before.programme != place.programme => Some(ANOTHER),
            (Some(Some(_)), Some(before)) if !(before.counts_groups() && place.counts_groups()) => {
                Some(SEVERAL)
            }
            (Some(Some(n)), _) if self.skipped_more_than(n) => Some(TOO_MANY_BYTES),
            (Some(Some(_)), Some(before)) if !(before.reads() && place.reads()) => Some(UNREAD),
            (Some(Some(_)), _) => None,
        };
        if place.counters.is_some() {
            self.skipped = 0;
            self.steady = lack.is_none();
            self.before = Some(place);
        }
        let now = match (lack, left) {
            (Some(Some(groups)), None) => {
                self.held = Some((frame, groups));
                None
            }
            (_, left) => Some((frame, left.map(Fill::Left))),
        };
        held.into_iter().chain(now)
    }

    /// Whether the bytes skipped since the last payload had room for more
    /// than `groups` frame groups.
    fn skipped_more_than(&self, groups: u64) -> bool {
        u128::from(self.skipped) * u128::from(self.groups)
            >= u128::from(self.bytes) * u128::from(groups + 1)
    }

    /// The stream has ended, or goes on at another sampling frequency, which
    /// is another stream: the group that is held, if one is.
    pub(crate) fn finish(&mut self) -> Option<Placed> {
        let (frame, _) = std::mem::take(self).held?;
        Some((frame, Some(Fill::Left(NOT_BORNE_OUT))))
    }
}

fn filled(mut frame: ProgramFrame, groups: u64) -> Placed {
    frame.leading_silence += groups * frame.samples() as u64;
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

    #[test]
    fn skipped_bytes_are_held_to_the_size_of_the_groups() {
        for (groups, skipped, missing, more) in [
            // the first two groups are enough to know it
            (2, 199, 1, false),
            (2, 200, 1, true),
            (2, 300, 2, true),
            (50, 299, 2, false),
            (50, u64::MAX, 511, true),
        ] {
            let filler = Filler {
                groups,
                bytes: 100 * groups,
                skipped,
                ..Filler::default()
            };
            assert_eq!(filler.skipped_more_than(missing), more, "{skipped}");
        }
    }
}
