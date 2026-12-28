//! Which part of an E-AC-3 programme its JOC payloads speak for.
//!
//! A frame group without a JOC payload is one of two things. A payload can be
//! lost out of a programme that goes on: the matrices of the group before hold
//! in its place. Or the objects can end there, as where a channel programme is
//! joined to an object programme: the matrices of the group before then say
//! nothing of what is heard, and the channels are the programme.
//!
//! The stream tells the two apart itself. A frame that carries JOC says so in
//! its bit stream information (TS 103 420 clause 8.3), under the checksum of
//! the frame, so a frame whose checksum holds and which no longer says it is
//! not one that lost its payload. How many payloads are missing in a row is no
//! measure of it: over runs of 192 groups taken out of 13 streams, holding the
//! matrices came closer to the whole stream than its channels did in 96 of 100
//! groups at every distance. A count decides only where the stream never said
//! it carries JOC ([`UNDECLARED_RUN`]). See `docs/joc.md`, *Where the objects
//! end*.

use std::borrow::Cow;
use std::fmt;

use oadec_eac3::{ChannelLoc, ProgramFrame, StreamType};
use oadec_emdf::joc::{Joc, JocHeader};
use oadec_emdf::oamd::{BedChannel, Oamd};
use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD, container};
use oadec_spatial::Program;

use crate::eac3_objects::FramePayloads;

/// The groups without a payload after which the objects have ended in a stream
/// that never declared its JOC extension, or whose metadata moved to another
/// substream: as many as the matrices are worth holding for. Past them the
/// worst tenth of the groups held falls off, to the error of silence at about
/// a hundred.
pub(crate) const UNDECLARED_RUN: u32 = 48;

/// What a decode of the objects is laid out for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JocShape {
    pub(crate) dmx_config: u8,
    pub(crate) channels: usize,
    pub(crate) objects: usize,
}

impl From<JocHeader> for JocShape {
    fn from(h: JocHeader) -> Self {
        Self {
            dmx_config: h.dmx_config,
            channels: h.num_channels,
            objects: h.num_objects,
        }
    }
}

impl fmt::Display for JocShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} objects over {} downmix channels (config {})",
            self.objects, self.channels, self.dmx_config
        )
    }
}

/// What one frame group says of its JOC payload.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct JocSeen {
    /// It has a payload with the id of JOC, one that does not read included.
    pub(crate) payload: bool,
    /// The layout of the payload that is used, if one is.
    pub(crate) shape: Option<JocShape>,
    /// The frame that carries the metadata declares the JOC extension.
    pub(crate) declares: bool,
    /// That frame is one of a dependent substream.
    pub(crate) dependent: bool,
    /// It decoded, and its checksum holds: what it does not carry is not
    /// there.
    pub(crate) sound: bool,
}

impl JocSeen {
    /// What `frame` says apart from its payloads.
    pub(crate) fn of(frame: &ProgramFrame) -> Self {
        let part = frame.metadata_part();
        let carrier = &part.decoded;
        Self {
            declares: matches!(carrier.bsi.joc_extension(), Some((true, _))),
            dependent: part.key.0 == StreamType::Dependent as u8,
            sound: carrier.crc_ok
                && !carrier.concealed
                && frame.undecoded_carrier_crc.is_none()
                && !frame.unresolved_crc,
            ..Self::default()
        }
    }
}

/// What a frame group is to the objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JocGroup {
    /// No payload has come yet.
    Before,
    /// It has a payload.
    Carries,
    /// It has none, and its own damage is told elsewhere: the matrices hold.
    Held,
    /// It has none and should: the matrices hold.
    Lost,
    /// The objects have ended: it is its channels.
    Channels,
}

/// What changes at a frame group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JocChange {
    /// The objects end; the channels go on alone.
    Ends,
    /// Payloads come after groups that were channels alone.
    Starts,
    /// The payloads are laid out in another way.
    Layout(JocShape, JocShape),
}

impl JocChange {
    /// The numbers of the payloads before it say nothing of those after it:
    /// between them were groups that had none. Payloads of another layout can
    /// still count on, and show what is missing between the two.
    pub(crate) fn counts_anew(self) -> bool {
        matches!(self, Self::Ends | Self::Starts)
    }
}

impl fmt::Display for JocChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ends => write!(f, "the JOC objects end, and the channels go on alone"),
            Self::Starts => write!(f, "JOC objects begin after channels alone"),
            Self::Layout(from, to) => write!(f, "the JOC layout changed from {from} to {to}"),
        }
    }
}

/// The JOC payloads of a programme, followed one frame group at a time. The
/// decodes of the objects and `verify` ask the same one.
#[derive(Debug, Default, Clone)]
pub(crate) struct JocPart {
    shape: Option<JocShape>,
    /// The last payload came in a frame that declared it, and whether that was
    /// one of a dependent substream; none before the first payload.
    last: Option<(bool, bool)>,
    /// Sound groups without a payload since then.
    absent: u32,
    channels: bool,
    /// A sound group came before the first payload.
    late: bool,
}

impl JocPart {
    /// Whether a sound group without a payload that `declares` as it does
    /// belongs to the channels alone.
    pub(crate) fn ends_at(&self, declares: bool, dependent: bool) -> bool {
        let Some((declared, carrier)) = self.last else {
            return false;
        };
        self.channels
            || !declares && (declared && carrier == dependent || self.absent + 1 >= UNDECLARED_RUN)
    }

    /// Takes the next frame group.
    pub(crate) fn take(&mut self, seen: JocSeen) -> (JocGroup, Option<JocChange>) {
        if seen.payload && (!self.channels || seen.shape.is_some()) {
            let began = self.last.is_none();
            let starts = std::mem::take(&mut self.channels) || began && self.late;
            self.absent = 0;
            // a declaration is read where the checksum bears it out
            let declared = self.last.is_some_and(|(declared, _)| declared);
            let declares = if seen.sound { seen.declares } else { declared };
            self.last = Some((declares, seen.dependent));
            let mut change = starts.then_some(JocChange::Starts);
            if let Some(shape) = seen.shape.filter(|_| seen.sound || self.shape.is_none()) {
                let before = self.shape.replace(shape);
                if let Some(before) = before.filter(|before| *before != shape) {
                    change = Some(JocChange::Layout(before, shape));
                }
            }
            return (JocGroup::Carries, change);
        }
        if self.last.is_none() {
            self.late |= seen.sound;
            return (JocGroup::Before, None);
        }
        if self.channels {
            return (JocGroup::Channels, None);
        }
        if !seen.sound {
            return (JocGroup::Held, None);
        }
        if self.ends_at(seen.declares, seen.dependent) {
            self.channels = true;
            return (JocGroup::Channels, Some(JocChange::Ends));
        }
        self.absent += 1;
        (JocGroup::Lost, None)
    }
}

/// The bed channel each channel of a part without objects is heard as, and
/// none where one of them has no place among the beds.
pub(crate) fn bed_channels(channels: &[ChannelLoc]) -> Option<Vec<BedChannel>> {
    let bed = |loc: &ChannelLoc| {
        Some(match loc {
            ChannelLoc::L => BedChannel::L,
            ChannelLoc::R => BedChannel::R,
            ChannelLoc::C => BedChannel::C,
            ChannelLoc::Lfe => BedChannel::LFE,
            ChannelLoc::Ls => BedChannel::Ls,
            ChannelLoc::Rs => BedChannel::Rs,
            ChannelLoc::Lrs => BedChannel::Lb,
            ChannelLoc::Rrs => BedChannel::Rb,
            ChannelLoc::Vhl => BedChannel::Tfl,
            ChannelLoc::Vhr => BedChannel::Tfr,
            _ => return None,
        })
    };
    channels.iter().map(bed).collect()
}

/// Follows the objects of a programme through its frame groups for a decode:
/// the part the payloads speak for, and where an output of one layout ends.
#[derive(Debug, Default)]
pub(crate) struct JocWatch {
    part: JocPart,
    program: Option<Program>,
    /// The channels go on where the objects end.
    channels_play: bool,
}

impl JocWatch {
    /// `channels_play` where the output has a place for channels without
    /// objects.
    pub(crate) fn new(channels_play: bool) -> Self {
        Self {
            channels_play,
            ..Self::default()
        }
    }

    /// Takes the next frame group if its payloads, by their first fields, are
    /// all of the layout and the programme there were: whatever the rest of
    /// them holds, the output goes on. Gives whether it was taken.
    pub(crate) fn goes_on(&mut self, frame: &ProgramFrame) -> bool {
        let (Some(shape), Some(program), false) =
            (self.part.shape, &self.program, self.part.channels)
        else {
            return false;
        };
        let fields = frame.metadata_skip_fields();
        let mut filled = fields.iter().filter(|field| !field.is_empty());
        let data = match (filled.next(), filled.next()) {
            (Some(one), None) => Cow::from(one),
            _ => Cow::from(container::joined(fields)),
        };
        let (mut objects, mut same) = (false, true);
        let opens = container::first_bytes(&data, |id, first| match id {
            PAYLOAD_ID_JOC => {
                objects = true;
                same &= JocHeader::parse(first).is_ok_and(|h| JocShape::from(h) == shape);
            }
            PAYLOAD_ID_OAMD => {
                same &= Oamd::parse_program(first).is_ok_and(|now| program.is_of(&now));
            }
            _ => {}
        });
        let goes_on = opens && objects && same;
        if goes_on {
            self.part.take(JocSeen {
                payload: true,
                ..JocSeen::of(frame)
            });
        }
        goes_on
    }

    /// Takes the next frame group with its payloads: what it is to the
    /// objects, what changes there, and why an output of one layout ends
    /// before it, if it does.
    pub(crate) fn take(
        &mut self,
        frame: &ProgramFrame,
        payloads: &FramePayloads,
    ) -> (JocGroup, Option<JocChange>, Option<Stop>) {
        let seen = JocSeen {
            payload: payloads.joc_seq.payloads > 0,
            shape: payloads.joc.as_ref().map(|joc| Joc::header(joc).into()),
            ..JocSeen::of(frame)
        };
        let (group, change) = self.part.take(seen);
        let mut stop = match change {
            Some(change @ JocChange::Layout(..)) => Some(Stop::Layout(change.to_string())),
            Some(change @ JocChange::Ends)
                if !self.channels_play || bed_channels(&frame.layout.channels).is_none() =>
            {
                Some(Stop::Ends(change.to_string()))
            }
            _ => None,
        };
        let whole = |oamd: &&Oamd| crate::damf::is_whole(oamd) && oamd.object_element().is_some();
        let mut programs = payloads.oamd.iter().map(|p| &p.oamd);
        match &self.program {
            None => {
                // the output opens at the first payload
                if payloads.joc_header().is_some() {
                    self.program = programs.next().map(Program::from_oamd);
                }
            }
            Some(program) if seen.sound && stop.is_none() => {
                let now = programs.find(whole);
                if let Some(now) = now.filter(|now| !program.is_of(&now.program)) {
                    let now = Program::from_oamd(now);
                    let said = format!(
                        "the object programme changed from {} to {}",
                        shown(program),
                        shown(&now)
                    );
                    stop = Some(Stop::Programme(said));
                }
            }
            Some(_) => {}
        }
        (group, change, stop)
    }
}

/// Why an output of one layout ends before a frame group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The JOC payloads are laid out in another way.
    Layout(String),
    /// The metadata is of other elements.
    Programme(String),
    /// The objects end.
    Ends(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Layout(what) | Self::Programme(what) | Self::Ends(what)) = self;
        f.write_str(what)
    }
}

fn shown(program: &Program) -> String {
    format!(
        "{} bed channels and {} objects",
        program.bed_channels().len(),
        program.isf_objects + program.dynamic_objects
    )
}

/// Whether the bytes of `data` from `end`, where a container ended or the skip
/// fields begin, to `at` are the zeros that fill them: a sync word there stands
/// where a container does, and not by chance among other data.
pub(crate) fn stands_after(data: &[u8], end: usize, at: usize) -> bool {
    data.get(end..at)
        .is_some_and(|fill| fill.iter().all(|&byte| byte == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: JocShape = JocShape {
        dmx_config: 3,
        channels: 5,
        objects: 15,
    };
    /// A sound group with a payload, one that lost it, and one of channels.
    const JOC: JocSeen = JocSeen {
        payload: true,
        shape: Some(SHAPE),
        declares: true,
        dependent: false,
        sound: true,
    };
    const LOST: JocSeen = JocSeen {
        payload: false,
        shape: None,
        ..JOC
    };
    const FLAT: JocSeen = JocSeen {
        declares: false,
        ..LOST
    };

    fn told(groups: &[JocSeen]) -> Vec<(JocGroup, Option<JocChange>)> {
        let mut part = JocPart::default();
        groups.iter().map(|&seen| part.take(seen)).collect()
    }

    #[test]
    fn a_lost_payload_is_held_for_as_long_as_the_stream_declares_it() {
        let mut groups = vec![JOC];
        groups.extend([LOST; 200]);
        groups.push(JOC);
        let told = told(&groups);
        assert!(told[1..201].iter().all(|t| *t == (JocGroup::Lost, None)));
        assert_eq!(told[201], (JocGroup::Carries, None));
    }

    #[test]
    fn the_objects_end_at_the_first_sound_group_that_no_longer_declares_them() {
        let damaged = JocSeen {
            sound: false,
            ..FLAT
        };
        let told = told(&[JOC, damaged, FLAT, FLAT, damaged, JOC, LOST]);
        assert_eq!(told[1], (JocGroup::Held, None), "damage says nothing");
        assert_eq!(told[2], (JocGroup::Channels, Some(JocChange::Ends)));
        assert_eq!(told[3], (JocGroup::Channels, None));
        assert_eq!(told[4], (JocGroup::Channels, None));
        assert_eq!(told[5], (JocGroup::Carries, Some(JocChange::Starts)));
        assert_eq!(told[6], (JocGroup::Lost, None));
    }

    #[test]
    fn a_count_decides_where_nothing_was_declared_or_the_carrier_is_another() {
        let undeclared = JocSeen {
            declares: false,
            ..JOC
        };
        let carried_apart = JocSeen {
            dependent: true,
            ..JOC
        };
        for first in [undeclared, carried_apart] {
            let mut groups = vec![first];
            groups.extend([FLAT; 60]);
            let told = told(&groups);
            let end = told.iter().position(|t| t.1 == Some(JocChange::Ends));
            assert_eq!(end, Some(UNDECLARED_RUN as usize));
            assert!(told[1..48].iter().all(|t| *t == (JocGroup::Lost, None)));
        }
        // and starts again at every payload
        let mut groups = vec![undeclared];
        for _ in 0..3 {
            groups.extend([FLAT; 47]);
            groups.push(undeclared);
        }
        assert!(told(&groups).iter().all(|t| t.1.is_none()));
    }

    #[test]
    fn another_layout_is_told_once_and_only_where_the_checksum_holds() {
        let other = JocShape {
            objects: 11,
            ..SHAPE
        };
        let changed = JocSeen {
            shape: Some(other),
            ..JOC
        };
        let damaged = JocSeen {
            sound: false,
            ..changed
        };
        let told = told(&[JOC, damaged, JOC, changed, changed, FLAT, JOC]);
        let changes: Vec<_> = told.iter().map(|t| t.1).collect();
        assert_eq!(changes[..3], [None; 3]);
        assert_eq!(changes[3], Some(JocChange::Layout(SHAPE, other)));
        assert_eq!(changes[4], None);
        assert_eq!(changes[5], Some(JocChange::Ends));
        assert_eq!(changes[6], Some(JocChange::Layout(other, SHAPE)));
    }

    #[test]
    fn a_payload_that_does_not_read_neither_ends_nor_begins_the_objects() {
        let unread = JocSeen { shape: None, ..JOC };
        let told = told(&[JOC, unread, FLAT, unread, JOC]);
        assert_eq!(told[1], (JocGroup::Carries, None));
        assert_eq!(told[3], (JocGroup::Channels, None));
        assert_eq!(told[4], (JocGroup::Carries, Some(JocChange::Starts)));
    }

    #[test]
    fn objects_that_begin_late_are_told_and_a_damaged_head_is_not() {
        let damaged = JocSeen {
            sound: false,
            ..FLAT
        };
        assert_eq!(
            told(&[FLAT, JOC])[1],
            (JocGroup::Carries, Some(JocChange::Starts))
        );
        assert_eq!(told(&[damaged, JOC])[1], (JocGroup::Carries, None));
    }

    #[test]
    fn each_channel_has_its_bed_and_one_without_a_bed_has_the_part_refused() {
        use ChannelLoc::{C, L, Lfe, Lrs, Ls, R, Rrs, Rs, Vhl, Vhr};
        let beds = bed_channels(&[L, C, R, Ls, Rs, Lfe, Lrs, Rrs, Vhl, Vhr]).unwrap();
        assert_eq!(
            beds,
            [
                BedChannel::L,
                BedChannel::C,
                BedChannel::R,
                BedChannel::Ls,
                BedChannel::Rs,
                BedChannel::LFE,
                BedChannel::Lb,
                BedChannel::Rb,
                BedChannel::Tfl,
                BedChannel::Tfr,
            ]
        );
        assert_eq!(bed_channels(&[L, R, ChannelLoc::Cs]), None);
    }

    #[test]
    fn a_sync_word_stands_after_zeros_alone() {
        let data = [1, 2, 0, 0, 0x58, 0x38];
        assert!(stands_after(&data, 2, 4));
        assert!(stands_after(&data, 4, 4));
        assert!(!stands_after(&data, 1, 4));
        assert!(!stands_after(&data, 5, 4), "inside the container");
    }
}
