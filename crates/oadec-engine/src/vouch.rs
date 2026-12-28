//! Whether the sound after a late access unit is the encoder's own.
//!
//! That a unit arrives late says that units are missing before it by the
//! habit of encoders, not by the format: one that lets its buffer run empty
//! in one step sends a unit as late, with none missing
//! ([`oadec_truehd::TimingModel::late_arrival`]). The next restart header
//! tells the two apart, by the check word of the samples before it and by
//! the output timing of every substream. So the units of such a stretch are
//! held back until that header is there ([`Lookout`]), and a copy of the
//! decoder reads them before the decode does ([`Vouched`]). The decode takes
//! every unit in its order either way, and nothing is held back elsewhere.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use oadec_truehd::{
    AccessUnit, DecodeStats, Decoder, MultiDecoder, PresentationOut, StreamConfig, StreamTiming,
    TimingModel, Unit,
};

/// The most units held back. A stretch that goes on longer is decoded as one
/// that nothing vouches for.
const MOST_UNITS: usize = 128;

/// The units from a late one to the one that ends its stretch.
type Stretch = Arc<[Unit]>;

/// Holds units back on their way to the decode.
#[derive(Debug, Default)]
pub(crate) struct Lookout {
    config: Option<StreamConfig>,
    timing: Option<TimingModel>,
    held: VecDeque<Unit>,
    /// The substreams without a restart header since the late unit, a bit
    /// each.
    waiting: u8,
    /// Units held back that go on now.
    ready: VecDeque<Unit>,
    told: Vec<Sender<Stretch>>,
}

impl Lookout {
    /// What a decode of these units is to ask.
    pub(crate) fn vouched(&mut self) -> Vouched {
        let (to, from) = channel();
        self.told.push(to);
        Vouched {
            from,
            next: None,
            until: 0,
        }
    }

    /// Takes the next unit of the stream and gives the next for the decode,
    /// after which [`Self::next`] gives the others there are.
    pub(crate) fn take<'u>(&mut self, unit: Cow<'u, Unit>) -> Option<Cow<'u, Unit>> {
        let late = self.is_late(&unit);
        if !late && self.held.is_empty() {
            return Some(unit);
        }
        let read = AccessUnit::parse(&unit.bytes, self.config.as_ref());
        let (restarts, all) = read.map_or((0, 0), |(au, _)| {
            (
                crate::burst::restarts_of(&au),
                !(u8::MAX << au.directory.len()),
            )
        });
        self.waiting = if late { all } else { self.waiting & all } & !restarts;
        // two streams may meet at a restart header
        if self.waiting == 0 && self.held.is_empty() {
            return Some(unit);
        }
        self.held.push_back(unit.into_owned());
        if self.waiting == 0 {
            let stretch: Stretch = self.held.iter().cloned().collect();
            self.told.retain(|to| to.send(Arc::clone(&stretch)).is_ok());
        }
        if self.waiting == 0 || self.held.len() == MOST_UNITS {
            self.end();
        }
        self.next().map(Cow::Owned)
    }

    pub(crate) fn next(&mut self) -> Option<Unit> {
        self.ready.pop_front()
    }

    /// No unit follows those held back.
    pub(crate) fn end(&mut self) {
        self.waiting = 0;
        self.ready.append(&mut self.held);
    }

    fn is_late(&mut self, unit: &Unit) -> bool {
        if unit.has_major_sync
            && let Ok((au, config)) = AccessUnit::parse(&unit.bytes, None)
            && let Some(sync) = &au.major_sync
        {
            let timing = StreamTiming::new(sync, &config);
            self.timing
                .get_or_insert_with(|| TimingModel::new(timing))
                .update_config(timing);
            self.config = Some(config);
        }
        let (Some(model), Some(&[a, b, c, d])) = (&mut self.timing, unit.bytes.first_chunk())
        else {
            return false;
        };
        let words = u16::from_be_bytes([a, b]) & 0xfff;
        model.begin_unit(u16::from_be_bytes([c, d]), words.into());
        model.end_unit();
        model.late_arrival().is_some()
    }
}

/// What a decode knows of the stretches to come.
#[derive(Debug)]
pub(crate) struct Vouched {
    from: Receiver<Stretch>,
    next: Option<Stretch>,
    /// The unit that ends the last stretch that is sound.
    until: u64,
}

impl Vouched {
    /// Whether the unit at `offset`, which the decoder `copy` is taken of is
    /// about to decode, is of a stretch whose sound is the encoder's.
    pub(crate) fn holds<D: Reads>(&mut self, offset: u64, copy: impl Fn() -> D) -> bool {
        while let Some(stretch) = self.next.take().or_else(|| self.from.try_recv().ok()) {
            if offset < stretch[0].offset {
                self.next = Some(stretch);
                break;
            }
            // one before the start of the decode is passed over
            if offset == stretch[0].offset && is_sound(copy(), &stretch) {
                self.until = stretch[stretch.len() - 1].offset;
            }
        }
        offset < self.until
    }
}

/// Whether `decoder` reads `units` without a fault up to a restart header
/// whose check word is that of the samples before it, with the output timing
/// of no substream interrupted.
fn is_sound(mut decoder: impl Reads, units: &[Unit]) -> bool {
    let faults = |(stats, timing): (&DecodeStats, &TimingModel)| {
        let unchecked = stats.lossless_mismatches + stats.lossless_checks_skipped;
        (unchecked, timing.output_jumps)
    };
    let before = decoder.counted().map(faults);
    for unit in units {
        let checks = decoder.counted().map(|(stats, _)| stats.lossless_checks);
        match decoder.read(&unit.bytes) {
            Some(true) => {}
            Some(false) => {
                let after = decoder.counted();
                return after.map(|(stats, _)| stats.lossless_checks) > checks
                    && after.map(faults) == before;
            }
            None => return false,
        }
    }
    false
}

/// A decoder of one presentation, as far as [`Vouched`] asks it.
pub(crate) trait Reads {
    /// Decodes a unit: whether its samples rest on what may be missing, or
    /// `None` where it has a fault. After one the check of the next restart
    /// header is not made.
    fn read(&mut self, unit: &[u8]) -> Option<bool>;

    fn counted(&self) -> Option<(&DecodeStats, &TimingModel)>;
}

impl Reads for Decoder {
    fn read(&mut self, unit: &[u8]) -> Option<bool> {
        let read = self.decode_following(unit).ok()?;
        (read.fault.is_none() && read.change.is_none()).then_some(read.decoded.suspect)
    }

    fn counted(&self) -> Option<(&DecodeStats, &TimingModel)> {
        Some((self.stats(), self.timing()))
    }
}

/// One presentation of a decoder of several.
impl Reads for (MultiDecoder, usize) {
    fn read(&mut self, unit: &[u8]) -> Option<bool> {
        match self.0.decode_concealing(unit).ok()?.presentation(self.1)? {
            PresentationOut::Available {
                decoded,
                fault: None,
            } => Some(decoded.suspect),
            _ => None,
        }
    }

    fn counted(&self) -> Option<(&DecodeStats, &TimingModel)> {
        Some((self.0.stats(self.1)?, self.0.timing(self.1)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENE: &[u8] = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.mlp");

    /// The scene with unit 543 `late` samples late.
    fn scene(late: u16) -> Vec<Unit> {
        let mut extractor = oadec_truehd::Extractor::new();
        extractor.push(SCENE);
        let mut units = Vec::new();
        while let Some(unit) = extractor.next_unit().unwrap() {
            units.push(unit);
        }
        units.extend(extractor.finish().unwrap().0);
        for unit in &mut units[543..] {
            delay(unit, late);
        }
        units
    }

    fn delay(unit: &mut Unit, samples: u16) {
        let at = u16::from_be_bytes([unit.bytes[2], unit.bytes[3]]).wrapping_add(samples);
        unit.bytes[2..4].copy_from_slice(&at.to_be_bytes());
    }

    /// How many units are given after each one taken, in their order.
    fn given(lookout: &mut Lookout, units: &[Unit]) -> Vec<usize> {
        let mut told = Vec::new();
        let each = units.iter().map(|unit| {
            let mut next = lookout.take(Cow::Borrowed(unit));
            while let Some(unit) = next {
                told.push(unit.offset);
                next = lookout.next().map(Cow::Owned);
            }
            told.len()
        });
        let each = each.collect();
        let want = units.iter().map(|unit| unit.offset);
        assert!(told.iter().copied().eq(want.take(told.len())));
        each
    }

    #[test]
    fn units_are_held_back_after_a_late_one_and_nowhere_else() {
        let units = scene(8);
        assert!(
            given(&mut Lookout::default(), &units)
                .into_iter()
                .eq(1..=units.len())
        );
        let units = scene(9);
        let mut lookout = Lookout::default();
        let mut vouched = lookout.vouched();
        // one that asks no more is told no more
        drop(lookout.vouched());
        let given = given(&mut lookout, &units);
        assert_eq!(lookout.told.len(), 1);
        let end = given[544..].iter().position(|&n| n > 543).unwrap() + 544;
        assert!((544..543 + MOST_UNITS).contains(&end), "{end}");
        assert_eq!(
            given[..end],
            Vec::from_iter((1..=543).chain([543].repeat(end - 543)))[..]
        );
        assert_eq!(given[end..], Vec::from_iter(end + 1..=units.len())[..]);
        let stretch = vouched.from.try_recv().unwrap();
        assert_eq!(stretch[..], units[543..=end]);
        assert!(vouched.from.try_recv().is_err());
        // a stretch before the first unit decoded is passed over
        let (to, from) = channel();
        vouched = Vouched {
            from,
            next: None,
            until: 0,
        };
        to.send(Arc::clone(&stretch)).unwrap();
        to.send(stretch).unwrap();
        let copy = || -> Decoder { unreachable!("asked of a unit within the stretch") };
        assert!(!vouched.holds(units[544].offset, copy));
        assert!(vouched.from.try_recv().is_err());
    }

    #[test]
    fn a_stretch_lasts_until_every_substream_has_had_its_header() {
        let mut units = scene(0);
        let restarts = |unit: &Unit| {
            let (au, _) = AccessUnit::parse(&unit.bytes, None).ok()?;
            Some(au.segments_start - 2 * au.directory.len())
        };
        let mut at = (543..units.len()).filter(|&k| restarts(&units[k]).is_some());
        let (one, next) = (at.next().unwrap(), at.next().unwrap());
        // a splice is no such place
        let mut spliced = units.clone();
        delay(&mut spliced[one], 9);
        let mut lookout = Lookout::default();
        let vouched = lookout.vouched();
        given(&mut lookout, &spliced[..=one]);
        assert!(vouched.from.try_recv().is_err());
        let directory = restarts(&units[one]).unwrap();
        // the header of the first substream is not there
        units[one].bytes[directory] ^= 0x40;
        for unit in &mut units[one - 1..] {
            delay(unit, 9);
        }
        let mut lookout = Lookout::default();
        let vouched = lookout.vouched();
        given(&mut lookout, &units);
        let stretch = vouched.from.try_recv().unwrap();
        assert_eq!(stretch[..], units[one - 1..=next]);
    }

    /// A decode told unit by unit: what it reads, and the checks held, not
    /// held and skipped and the output timings interrupted after it.
    struct Told {
        units: std::vec::IntoIter<(Option<bool>, [u64; 4])>,
        stats: DecodeStats,
        timing: TimingModel,
    }

    impl Reads for Told {
        fn read(&mut self, _: &[u8]) -> Option<bool> {
            let (read, [held, not, skipped, jumps]) = self.units.next().unwrap();
            self.stats.lossless_checks += held + not;
            self.stats.lossless_mismatches += not;
            self.stats.lossless_checks_skipped += skipped;
            self.timing.output_jumps += jumps;
            read
        }

        fn counted(&self) -> Option<(&DecodeStats, &TimingModel)> {
            Some((&self.stats, &self.timing))
        }
    }

    #[test]
    fn sound_is_what_the_header_at_the_end_vouches_for() {
        let units = scene(0);
        let config = StreamTiming {
            samples_per_au: 40,
            sampling_frequency: 48_000,
            peak_data_rate: 0,
            variable_rate: true,
        };
        let (on, end) = (Some(true), Some(false));
        let none = [0; 4];
        for (told, want) in [
            (vec![(on, none), (on, none), (end, [1, 0, 0, 0])], true),
            // no check, one that fails, one that is not made
            (vec![(on, none), (end, none)], false),
            (vec![(on, none), (end, [0, 1, 0, 0])], false),
            (vec![(on, none), (end, [0, 0, 1, 0])], false),
            (vec![(on, [0, 0, 1, 0]), (end, [1, 0, 0, 0])], false),
            // one before the end says nothing of what follows it
            (vec![(on, [1, 0, 0, 0]), (end, none)], false),
            (vec![(on, [0, 1, 0, 0]), (end, [1, 0, 0, 0])], false),
            // the output timing of another substream
            (vec![(on, none), (end, [1, 0, 0, 1])], false),
            // a unit with a fault, and no end
            (vec![(on, none), (None, none)], false),
            (vec![(on, none), (on, [1, 0, 0, 0])], false),
        ] {
            let units = &units[..told.len()];
            let decoder = Told {
                units: told.clone().into_iter(),
                stats: DecodeStats::default(),
                timing: TimingModel::new(config),
            };
            assert_eq!(is_sound(decoder, units), want, "{told:?}");
        }
    }

    #[test]
    fn a_stretch_without_an_end_is_let_go() {
        let units = scene(9);
        let mut lookout = Lookout::default();
        let vouched = lookout.vouched();
        given(&mut lookout, &units[..543]);
        // no restart header comes
        let mut on = vec![units[543].clone()];
        for k in 0..200 {
            let mut unit = units[544].clone();
            unit.offset += k;
            delay(&mut unit, 40 * k as u16);
            on.push(unit);
        }
        let each = given(&mut lookout, &on);
        assert_eq!(each[..MOST_UNITS - 1], [0; MOST_UNITS - 1]);
        assert_eq!(each[MOST_UNITS - 1..], Vec::from_iter(MOST_UNITS..=201)[..]);
        // the stream ends in it
        let mut lookout = Lookout::default();
        given(&mut lookout, &units[..543]);
        assert_eq!(given(&mut lookout, &units[543..560]), [0; 17]);
        lookout.end();
        assert_eq!(std::iter::from_fn(|| lookout.next()).count(), 17);
        // a unit that does not read ends it too
        let mut broken = units[543..560].to_vec();
        broken[3].bytes.truncate(5);
        let mut lookout = Lookout::default();
        given(&mut lookout, &units[..543]);
        assert_eq!(given(&mut lookout, &broken)[..5], [0, 0, 0, 4, 5]);
        assert!(vouched.from.try_recv().is_err());
    }
}
