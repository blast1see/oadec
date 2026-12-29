//! Whether the sound after a late access unit is the encoder's own.
//!
//! That a unit arrives late says that units are missing before it by the
//! habit of encoders, not by the format: one that lets its buffer run empty
//! in one step sends a unit as late, with none missing
//! ([`oadec_truehd::TimingModel::late_arrival`]). The next restart header
//! tells the two apart, by the check word of the samples before it and by
//! the output timing of every substream. So the units of such a stretch are
//! held back until that header is there, and a copy of the decoder reads
//! them as they come ([`Lookout`]). Nothing is held back elsewhere.
//!
//! A [`Lookout`] stands right before the decode, on its thread and behind
//! everything else that keeps units waiting: the decoder it asks has come to
//! the unit before, so which unit is late and where the stretch of each
//! presentation ends is the decoder's to say, and nobody else's.

use oadec_truehd::{
    DecodeStats, Decoder, MAX_PRESENTATIONS, MultiDecoder, PresentationOut, TimingModel, Unit,
};

/// The most units held back. A stretch that goes on longer is decoded as one
/// that nothing vouches for.
const MOST_UNITS: usize = 128;

/// What a presentation came to in a unit read ahead of its decode.
#[derive(Debug, Clone, Copy)]
struct Read {
    lost_before: bool,
    suspect: bool,
    /// The lossless checks made so far, and what speaks against the sound:
    /// those that do not hold or were not made, units over their `max_bits`,
    /// and output timings interrupted, of any substream.
    checks: u64,
    faults: [u64; 4],
}

impl Read {
    fn of((lost_before, suspect): (bool, bool), stats: &DecodeStats, timing: &TimingModel) -> Self {
        Self {
            lost_before,
            suspect,
            checks: stats.lossless_checks,
            faults: [
                stats.lossless_mismatches,
                stats.lossless_checks_skipped,
                stats.max_bits_violations,
                timing.output_jumps,
            ],
        }
    }
}

/// `None` for a presentation that has a fault in the unit, changes at it or
/// is not there.
type Reads = [Option<Read>; MAX_PRESENTATIONS];

type Reader = dyn FnMut(&[u8]) -> Reads + Send;

/// A copy of the decoder of each presentation of a decode, in their order,
/// which reads the units held back.
pub(crate) struct Ear(Box<Reader>);

impl std::fmt::Debug for Ear {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ear")
    }
}

impl Ear {
    pub(crate) fn of(mut decoders: Vec<Option<Decoder>>) -> Self {
        Self(Box::new(move |unit| {
            let mut reads = [None; MAX_PRESENTATIONS];
            for (read, decoder) in reads.iter_mut().zip(&mut decoders) {
                *read = decoder.as_mut().and_then(|decoder| {
                    let made = decoder.decode_following(unit).ok()?;
                    if made.fault.is_some() || made.change.is_some() {
                        return None;
                    }
                    let said = (made.decoded.lost_before, made.decoded.suspect);
                    Some(Read::of(said, decoder.stats(), decoder.timing()))
                });
            }
            reads
        }))
    }

    /// Of the one decoder of `presentations`.
    pub(crate) fn of_every(mut decoder: MultiDecoder, presentations: Vec<usize>) -> Self {
        Self(Box::new(move |unit| {
            let mut said = [None; MAX_PRESENTATIONS];
            if let Ok(made) = decoder.decode_concealing(unit) {
                for (said, &p) in said.iter_mut().zip(&presentations) {
                    if let Some(PresentationOut::Available {
                        decoded,
                        fault: None,
                    }) = made.presentation(p)
                    {
                        *said = Some((p, (decoded.lost_before, decoded.suspect)));
                    }
                }
            }
            said.map(|said| {
                let (p, said) = said?;
                Some(Read::of(said, decoder.stats(p)?, decoder.timing(p)?))
            })
        }))
    }
}

/// The stretch a presentation is in: the first of the units held that is of
/// it, and what was counted there.
#[derive(Debug, Clone, Copy)]
struct Stretch {
    from: usize,
    at: Read,
}

/// Units that go on to the decode, and for which of its presentations their
/// sound is vouched for, a bit each.
pub(crate) type Ready = Vec<(Unit, u8)>;

/// Holds units back before a decode.
#[derive(Debug, Default)]
pub(crate) struct Lookout {
    ear: Option<Ear>,
    held: Ready,
    stretches: [Option<Stretch>; MAX_PRESENTATIONS],
}

impl Lookout {
    /// Takes the next unit of the decode, which is `late` for one of its
    /// presentations or not. `None` where it is decoded as it comes, and else
    /// the units to decode now, which may be none yet.
    pub(crate) fn hear(
        &mut self,
        unit: &Unit,
        late: bool,
        ear: impl FnOnce() -> Ear,
    ) -> Option<Ready> {
        if self.ear.is_none() && !late {
            return None;
        }
        let reads = self.ear.get_or_insert_with(ear).0(&unit.bytes);
        self.held.push((unit.clone(), 0));
        for (p, (stretch, read)) in self.stretches.iter_mut().zip(reads).enumerate() {
            *stretch = match (*stretch, read) {
                (Some(Stretch { from, at }), Some(read)) if !read.suspect => {
                    // of the header that ends the stretch, and of no other
                    if read.checks > at.checks && read.faults == at.faults {
                        for (_, sound) in &mut self.held[from..] {
                            *sound |= 1 << p;
                        }
                    }
                    None
                }
                (Some(Stretch { from, mut at }), Some(read)) => {
                    at.checks = read.checks;
                    Some(Stretch { from, at })
                }
                (None, Some(at)) if at.lost_before => Some(Stretch {
                    from: self.held.len() - 1,
                    at,
                }),
                _ => None,
            };
        }
        let over = self.held.len() == MOST_UNITS || self.stretches.iter().all(Option::is_none);
        Some(if over { self.end() } else { Ready::new() })
    }

    /// The units held back, after which none is.
    pub(crate) fn end(&mut self) -> Ready {
        std::mem::take(self).held
    }
}

#[cfg(test)]
mod tests {
    use oadec_truehd::AccessUnit;

    use super::*;
    use crate::decode::{Order, Session};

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

    /// Has `session` decode `units` as they come from `lookout`: how many it
    /// has decoded after each of them came, and the ones that are vouched for.
    fn decoded(session: &mut Session, units: &[Unit]) -> (Vec<usize>, Vec<usize>, Lookout) {
        let (mut lookout, mut sound) = (Lookout::default(), Vec::new());
        let mut at = units.iter().enumerate();
        let mut done = 0;
        let each = units.iter().map(|unit| {
            let ear = || Ear::of(vec![session.copy()]);
            let ready = lookout.hear(unit, session.is_late(unit), ear);
            for (unit, vouched) in ready.unwrap_or_else(|| vec![(unit.clone(), 0)]) {
                let (k, next) = at.next().unwrap();
                assert_eq!(unit, *next);
                sound.extend((vouched != 0).then_some(k));
                session.decode(&unit, &mut Vec::new()).unwrap();
                done += 1;
            }
            done
        });
        (each.collect(), sound, lookout)
    }

    fn session(presentation: usize) -> Session {
        Session::new(presentation, false, Order::Stream)
    }

    #[test]
    fn units_are_held_back_after_a_late_one_and_nowhere_else() {
        let units = scene(8);
        let (each, sound, _) = decoded(&mut session(2), &units);
        assert!(each.into_iter().eq(1..=units.len()) && sound.is_empty());
        let units = scene(9);
        let end = (544..).find(|&k| units[k].has_major_sync).unwrap();
        assert!((544..543 + MOST_UNITS).contains(&end), "{end}");
        let (each, sound, _) = decoded(&mut session(2), &units);
        assert_eq!(each[..543], Vec::from_iter(1..=543)[..]);
        assert_eq!(each[543..end], vec![543; end - 543][..]);
        assert_eq!(each[end..], Vec::from_iter(end + 1..=units.len())[..]);
        assert_eq!(sound, Vec::from_iter(543..=end));
    }

    #[test]
    fn a_stretch_lasts_until_the_substreams_of_the_presentation_have_their_header() {
        let mut units = scene(0);
        let mut at = (543..units.len()).filter(|&k| units[k].has_major_sync);
        let (one, next) = (at.next().unwrap(), at.next().unwrap());
        // a splice is no such place
        let mut spliced = units.clone();
        delay(&mut spliced[one], 9);
        let (each, sound, _) = decoded(&mut session(2), &spliced[..=one]);
        assert!(each.into_iter().eq(1..=one + 1) && sound.is_empty());
        // the last substream has no header in the first of the two
        let (au, _) = AccessUnit::parse(&units[one].bytes, None).unwrap();
        let last = au.segments_start - 2;
        units[one].bytes[last] ^= 0x40;
        for unit in &mut units[one - 1..] {
            delay(unit, 9);
        }
        for (presentation, end) in [(2, one), (3, next)] {
            let (each, _, _) = decoded(&mut session(presentation), &units);
            assert_eq!(
                each[one - 2..end],
                vec![one - 1; end - one + 2][..],
                "{presentation}"
            );
            assert_eq!(each[end], end + 1);
        }
    }

    #[test]
    fn no_unit_is_late_where_none_is_decoded() {
        let units = scene(9);
        let mut before = session(2);
        before.start_at(1e6);
        let (each, sound, _) = decoded(&mut before, &units);
        assert!(each.into_iter().eq(1..=units.len()) && sound.is_empty());
        for ended in [
            |s: &mut Session| s.gone = true,
            |s: &mut Session| {
                s.over = true;
            },
        ] {
            let mut session = session(2);
            decoded(&mut session, &units[..543]);
            assert!(session.is_late(&units[543]));
            ended(&mut session);
            assert!(!session.is_late(&units[543]));
        }
    }

    /// What is read of a unit after missing ones (`l`), of a suspect one
    /// (`s`) and of one that is neither, with the checks and faults so far.
    fn read(what: char, checks: u64, faults: [u64; 4]) -> Option<Read> {
        Some(Read {
            lost_before: what == 'l',
            suspect: "ls".contains(what),
            checks,
            faults,
        })
    }

    /// The units given after each of `reads`, and those vouched for.
    fn told(reads: &[Vec<Option<Read>>]) -> (Vec<usize>, Vec<u8>) {
        let units = scene(0);
        let mut each = std::collections::VecDeque::from(reads.to_vec());
        let mut ear = Some(Ear(Box::new(move |_| {
            let mut reads = each.pop_front().unwrap();
            reads.resize(MAX_PRESENTATIONS, None);
            reads.try_into().unwrap()
        })));
        let mut lookout = Lookout::default();
        let mut sound = Vec::new();
        let given = units[..reads.len()].iter().map(|unit| {
            let ready = lookout.hear(unit, true, || ear.take().unwrap()).unwrap();
            sound.extend(ready.iter().map(|(_, sound)| *sound));
            ready.len()
        });
        (given.collect(), sound)
    }

    #[test]
    fn sound_is_what_the_header_at_the_end_vouches_for() {
        let none = [0; 4];
        let on = || read('s', 5, none);
        let begin = || read('l', 5, none);
        for (rest, want) in [
            (vec![on(), read('.', 6, none)], 1),
            // no check at the end, or one before it
            (vec![on(), read('.', 5, none)], 0),
            (vec![read('s', 6, none), read('.', 6, none)], 0),
            // one that fails, one not made, a unit over its bits, and the
            // output timing of another substream
            (vec![on(), read('.', 6, [1, 0, 0, 0])], 0),
            (vec![on(), read('.', 6, [0, 1, 0, 0])], 0),
            (vec![on(), read('.', 6, [0, 0, 1, 0])], 0),
            (vec![on(), read('.', 6, [0, 0, 0, 1])], 0),
            (
                vec![read('s', 5, [0, 0, 0, 1]), read('.', 6, [0, 0, 0, 1])],
                0,
            ),
            // units are missing within it, which that says
            (vec![begin(), read('.', 6, [0, 0, 0, 1])], 0),
        ] {
            let reads: Vec<_> = [vec![begin()], rest].concat();
            let reads: Vec<_> = reads.into_iter().map(|read| vec![read]).collect();
            assert_eq!(told(&reads), (vec![0, 0, 3], vec![want; 3]), "{reads:?}");
        }
        // a unit with a fault, which is given with those before it
        let reads = [vec![begin()], vec![on()], vec![None]];
        assert_eq!(told(&reads), (vec![0, 0, 3], vec![0; 3]));
    }

    #[test]
    fn what_speaks_against_the_sound_is_what_the_decoder_counts() {
        let stats = DecodeStats {
            lossless_checks: 5,
            lossless_mismatches: 1,
            lossless_checks_skipped: 2,
            max_bits_violations: 3,
            ..DecodeStats::default()
        };
        let mut session = session(2);
        decoded(&mut session, &scene(0)[..1]);
        let mut timing = session.copy().unwrap().timing().clone();
        timing.output_jumps = 4;
        let read = Read::of((true, true), &stats, &timing);
        assert_eq!((read.checks, read.faults), (5, [1, 2, 3, 4]));
    }

    #[test]
    fn a_unit_with_a_fault_ends_the_stretch() {
        let mut units = scene(9);
        let middle = units[546].bytes.len() / 2;
        units[546].bytes[middle] ^= 1;
        let (each, sound, _) = decoded(&mut session(2), &units);
        assert_eq!(each[542..548], [543, 543, 543, 543, 547, 548]);
        assert!(sound.is_empty());
    }

    #[test]
    fn each_presentation_is_vouched_for_as_far_as_its_own_header() {
        let none = [0; 4];
        let (begin, on, end) = (read('l', 5, none), read('s', 5, none), read('.', 6, none));
        // units are missing after the header of the first
        let lost = read('l', 6, none);
        let bad = read('.', 6, [0, 1, 0, 1]);
        let reads = [
            vec![begin, begin],
            vec![end, on],
            vec![lost, begin],
            vec![bad, bad],
        ];
        assert_eq!(told(&reads), (vec![0, 0, 0, 4], vec![1, 1, 0, 0]));
        // the second begins later, and is vouched for from there
        let before = read('.', 5, none);
        let reads = [vec![begin, before], vec![on, begin], vec![end, end]];
        assert_eq!(told(&reads), (vec![0, 0, 3], vec![1, 3, 3]));
        // the first ends in a fault, the second is sound
        let reads = [vec![begin, begin], vec![None, on], vec![None, end]];
        assert_eq!(told(&reads), (vec![0, 0, 3], vec![2; 3]));
    }

    #[test]
    fn a_stretch_without_an_end_is_let_go() {
        let mut reads = vec![vec![read('s', 5, [0; 4])]; MOST_UNITS];
        reads[0] = vec![read('l', 5, [0; 4])];
        let mut given = vec![0; MOST_UNITS - 1];
        given.push(MOST_UNITS);
        assert_eq!(told(&reads), (given, vec![0; MOST_UNITS]));
        // the stream ends in it
        let units = scene(9);
        let (each, _, mut lookout) = decoded(&mut session(2), &units[..560]);
        assert_eq!(each[559], 543);
        let held = lookout.end();
        assert_eq!(held.len(), 17);
        assert!(
            held.iter()
                .zip(&units[543..])
                .all(|(held, unit)| *held == (unit.clone(), 0))
        );
        assert!(lookout.end().is_empty());
    }
}
