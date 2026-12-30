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
//! it carries JOC ([`UNDECLARED_RUN`]).
//!
//! Where a dependent substream carries the payloads, the declaration is in it,
//! and a group without that substream has nobody to say it. The independent
//! substream speaks for itself then: what it states of its own coding
//! ([`Stated`]) is one thing through a programme, in every frame of the 61
//! streams of that kind measured, so another statement is another programme.
//! With the same one the substream can be lost, and is given a few groups to
//! come back ([`CARRIER_AWAY_RUN`]). See `docs/joc.md`, *Where the objects
//! end*.

use std::borrow::Cow;
use std::fmt;

use oadec_eac3::{ChannelLoc, Downmix, FrameHeader, Part, ProgramFrame, StreamType};
use oadec_emdf::joc::JocHeader;
use oadec_emdf::oamd::{BedChannel, Oamd};
use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD, container};
use oadec_spatial::Program;

use crate::eac3_objects::FramePayloads;

/// The groups without a payload after which the objects have ended in a stream
/// that never declared its JOC extension: as many as the matrices are worth
/// holding for. Past them the worst tenth of the groups held falls off, to the
/// error of silence at about a hundred.
pub(crate) const UNDECLARED_RUN: u32 = 48;

/// The groups in a row without the substream that carried the payloads after
/// which it has gone, where the rest of the programme states what it did. The
/// matrices have lost a part of their input with it, so nothing is gained by
/// holding them for long.
pub(crate) const CARRIER_AWAY_RUN: u32 = 3;

/// What a substream states of its own coding in the head of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stated {
    header: FrameHeader,
    bsmod: u8,
    dialnorm: u8,
    downmix: Option<Downmix>,
    metadata: (bool, bool),
    extension: Option<(bool, u8)>,
}

impl Stated {
    fn of(part: &Part) -> Self {
        let bsi = &part.decoded.bsi;
        Self {
            header: part.decoded.header.clone(),
            bsmod: bsi.bsmod,
            dialnorm: bsi.dialnorm,
            downmix: bsi.downmix,
            metadata: (bsi.mixing_metadata, bsi.info_metadata),
            extension: bsi.joc_extension(),
        }
    }
}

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
#[derive(Debug, Clone, Default)]
pub(crate) struct JocSeen {
    /// It has a payload with the id of JOC, one that does not read included.
    pub(crate) payload: bool,
    /// The layout its first payload states, if it reads as far.
    pub(crate) shape: Option<JocShape>,
    /// The matrices of that payload are used.
    pub(crate) used: bool,
    /// A frame of the group declares the JOC extension.
    pub(crate) declares: bool,
    /// The substream of the metadata, the last of the group: the number of a
    /// dependent one, none for the independent one.
    pub(crate) carrier: Option<u8>,
    /// What the independent substream states; none where its frame is damaged,
    /// which says nothing of the programme.
    pub(crate) independent: Option<Stated>,
    /// It decoded, and its checksum holds: what it does not carry is not
    /// there.
    pub(crate) sound: bool,
}

impl JocSeen {
    /// What `frame` says apart from its payloads.
    pub(crate) fn of(frame: &ProgramFrame) -> Self {
        let part = frame.metadata_part();
        let carrier = &part.decoded;
        let declares = |part: &Part| matches!(part.decoded.bsi.joc_extension(), Some((true, _)));
        let whole = |part: &Part| part.decoded.crc_ok && !part.decoded.concealed;
        // `sound` says it of the substream of the metadata
        let mut beside = frame.parts.iter().filter(|part| whole(part));
        Self {
            declares: declares(part) || beside.any(declares),
            carrier: (part.key.0 == StreamType::Dependent as u8).then_some(part.key.1),
            independent: Some(&frame.parts[0])
                .filter(|part| whole(part))
                .map(Stated::of),
            sound: carrier.crc_ok
                && !carrier.concealed
                && frame.undecoded_carrier_crc.is_none()
                && !frame.unresolved_crc,
            ..Self::default()
        }
    }

    /// What `frame` says with its `payloads`.
    pub(crate) fn with(frame: &ProgramFrame, payloads: &FramePayloads) -> Self {
        Self {
            payload: payloads.joc_seq.payloads > 0,
            shape: payloads.joc_header().map(Into::into),
            used: payloads.joc.is_some(),
            ..Self::of(frame)
        }
    }

    /// The group is channels alone, and whole: it has no payload, and nothing
    /// says that one was lost.
    pub(crate) fn is_channels(&self) -> bool {
        self.sound && !self.payload && !self.declares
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
    /// The last group with a payload; none before the first.
    last: Option<Carried>,
    /// Sound groups without a payload since then.
    absent: u32,
    channels: bool,
    /// A sound group came before the first payload.
    late: bool,
}

/// How a payload came.
#[derive(Debug, Clone)]
struct Carried {
    /// Its frame declared it.
    declared: bool,
    carrier: Option<u8>,
    /// What the independent substream stated beside it, or beside the last
    /// one before it whose frame was whole.
    independent: Option<Stated>,
}

impl JocPart {
    /// Whether the sound group without a payload that `seen` is belongs to the
    /// channels alone.
    pub(crate) fn ends_at(&self, seen: &JocSeen) -> bool {
        let Some(last) = &self.last else {
            return false;
        };
        if self.channels || seen.declares {
            return self.channels;
        }
        let run = self.absent + 1;
        // substreams come in the order of their numbers, the independent one
        // first: behind the last one of this group there is none
        if seen.carrier < last.carrier {
            let states = seen.independent.as_ref().zip(last.independent.as_ref());
            states.is_some_and(|(now, before)| now != before) || run >= CARRIER_AWAY_RUN
        } else {
            last.declared || run >= UNDECLARED_RUN
        }
    }

    /// Whether a payload has come.
    pub(crate) fn began(&self) -> bool {
        self.last.is_some()
    }

    /// Takes the next frame group.
    pub(crate) fn take(&mut self, seen: JocSeen) -> (JocGroup, Option<JocChange>) {
        if seen.payload && (!self.channels || seen.used) {
            let began = self.last.is_none();
            let starts = std::mem::take(&mut self.channels) || began && self.late;
            self.absent = 0;
            // what a frame says of itself is read where the checksum bears it
            // out, and what the frames before it said holds where not
            let (declares, carrier) = match &self.last {
                Some(last) if !seen.sound => (last.declared, last.carrier),
                _ => (seen.declares && seen.sound, seen.carrier),
            };
            let before = self.last.take().and_then(|last| last.independent);
            self.last = Some(Carried {
                declared: declares,
                carrier,
                independent: seen.independent.or(before),
            });
            let mut change = starts.then_some(JocChange::Starts);
            // one that is not used lays out nothing but the output it opens
            let counts = seen.sound && seen.used || self.shape.is_none();
            if let Some(shape) = seen.shape.filter(|_| counts) {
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
        if self.ends_at(&seen) {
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

/// Whether every channel a group without objects is played as has a place
/// beside objects made of `own`: a group of other channels is played as its
/// independent substream has it, which carries the whole sound
/// (`docs/eac3.md`).
fn all_play(frame: &ProgramFrame, own: &[ChannelLoc]) -> bool {
    let same = !frame.layout_changed && frame.layout.channels == own;
    let played = &frame.parts[0].locations;
    bed_channels(own).is_some() && (same || played.iter().all(|channel| own.contains(channel)))
}

/// Whether two groups carry the same channels, in whatever order: which
/// substream a channel comes in is not what the programme is.
pub(crate) fn are_the_same(a: &[ChannelLoc], b: &[ChannelLoc]) -> bool {
    a.len() == b.len() && a.iter().all(|loc| b.contains(loc))
}

/// Whether the substreams of `frame` carry the channels `own`, all of them and
/// no others, whatever the decoder laid the programme out for.
pub(crate) fn is_made_of(frame: &ProgramFrame, own: &[ChannelLoc]) -> bool {
    let coded = |loc: &ChannelLoc| frame.parts.iter().any(|part| part.locations.contains(loc));
    let mut all = frame.parts.iter().flat_map(|part| &part.locations);
    all.all(|loc| own.contains(loc)) && own.iter().all(coded)
}

/// Channel `loc` of `frame` as the programme has it, or else as the substreams
/// have it: the last one that carries it, unless that one is concealed.
pub(crate) fn channel_of(frame: &ProgramFrame, loc: ChannelLoc) -> Option<&[f32]> {
    if let Some(i) = frame.layout.channels.iter().position(|own| *own == loc) {
        return Some(frame.channel(i));
    }
    let carrying = |part: &&Part| part.locations.contains(&loc);
    let part = (frame.parts.iter().rev())
        .find(|part| carrying(part) && !part.decoded.crc_concealed)
        .or_else(|| frame.parts.iter().find(carrying))?;
    let coded = part.locations.iter().position(|own| *own == loc)?;
    Some(&part.decoded.pcm[coded])
}

/// Follows the objects of a programme through its frame groups for a decode:
/// the part the payloads speak for, and where an output of one layout ends.
#[derive(Debug, Default)]
pub(crate) struct JocWatch {
    part: JocPart,
    program: Option<Program>,
    /// The channels go on where the objects end.
    channels_play: bool,
    /// Every part has an output of its own: after a stop the next part is
    /// followed.
    follows: bool,
    /// Where the stream begins with channels alone, the objects that come.
    found: Option<Found>,
}

/// The first objects behind channels alone, as they were found ahead.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    /// What they are made of.
    pub(crate) channels: Vec<ChannelLoc>,
    pub(crate) shape: JocShape,
    pub(crate) program: Program,
}

impl Found {
    /// Whether `frame`, the first group with objects, has these.
    fn are_of(&self, frame: &ProgramFrame, shape: JocShape, program: &Program) -> bool {
        self.shape == shape && self.program == *program && is_made_of(frame, &self.channels)
    }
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

    /// One that goes on with the next part where an output of one layout
    /// ends.
    pub(crate) fn following(mut self, on: bool) -> Self {
        self.follows = on;
        self
    }

    /// The stream begins with channels alone, before the objects `found`.
    pub(crate) fn behind_channels(&mut self, found: Option<Found>) {
        self.found = found;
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
        let seen = JocSeen::with(frame, payloads);
        let sound = seen.sound;
        let ahead = self.channels_play && self.found.is_some() && seen.is_channels();
        let (group, change) = self.part.take(seen);
        let alone = group == JocGroup::Channels || group == JocGroup::Before && ahead;
        let own = (self.found.as_ref()).map_or(&frame.layout.channels, |found| &found.channels);
        let unheard = alone && self.channels_play && !all_play(frame, own);
        let mut stop = match change {
            Some(change @ JocChange::Layout(..)) => Some(Stop::Layout(change.to_string())),
            // a payload that no output could open with has begun no objects,
            // and none end behind it
            _ if self.program.is_none() => unheard.then(|| {
                Stop::Channels("a channel before the JOC objects has no loudspeaker".to_string())
            }),
            Some(change @ JocChange::Ends) if unheard || !self.channels_play => {
                Some(Stop::Ends(change.to_string()))
            }
            None if unheard => Some(Stop::Ends(
                "a channel after the JOC objects has no loudspeaker".to_string(),
            )),
            _ => None,
        };
        let whole = |oamd: &&Oamd| crate::damf::is_whole(oamd) && oamd.object_element().is_some();
        let mut programs = payloads.oamd.iter().map(|p| &p.oamd);
        match &self.program {
            None => {
                // the output opens at the first payload
                if let Some(header) = payloads.joc_header() {
                    self.program = programs.next().map(Program::from_oamd);
                    let found = self.found.as_ref().zip(self.program.as_ref());
                    if stop.is_none()
                        && !payloads.wait_for_programme(frame, true)
                        && found.is_some_and(|(f, now)| !f.are_of(frame, header.into(), now))
                    {
                        stop = Some(Stop::Others(
                            "the JOC objects are not those the stream had when it was read ahead"
                                .to_string(),
                        ));
                    }
                }
            }
            Some(program) if sound && stop.is_none() => {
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
        if self.follows && stop.is_some() {
            // the next output opens with the programme of this group, or of
            // the first that has one
            let own = payloads.joc_header().and(payloads.oamd.first());
            self.program = own.map(|p| Program::from_oamd(&p.oamd));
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
    /// The channels before the first objects cannot be played.
    Channels(String),
    /// The first objects behind channels are not those that were found ahead.
    Others(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Layout(what)
        | Self::Programme(what)
        | Self::Ends(what)
        | Self::Channels(what)
        | Self::Others(what)) = self;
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
        used: true,
        declares: true,
        carrier: None,
        independent: None,
        sound: true,
    };
    const LOST: JocSeen = JocSeen {
        payload: false,
        shape: None,
        used: false,
        ..JOC
    };
    const FLAT: JocSeen = JocSeen {
        declares: false,
        ..LOST
    };

    fn told(groups: &[JocSeen]) -> Vec<(JocGroup, Option<JocChange>)> {
        let mut part = JocPart::default();
        groups.iter().map(|seen| part.take(seen.clone())).collect()
    }

    #[test]
    fn a_lost_payload_is_held_for_as_long_as_the_stream_declares_it() {
        let mut groups = vec![JOC];
        groups.extend(vec![LOST; 200]);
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
        let told = told(&[JOC, damaged.clone(), FLAT, FLAT, damaged, JOC, LOST]);
        assert_eq!(told[1], (JocGroup::Held, None), "damage says nothing");
        assert_eq!(told[2], (JocGroup::Channels, Some(JocChange::Ends)));
        assert_eq!(told[3], (JocGroup::Channels, None));
        assert_eq!(told[4], (JocGroup::Channels, None));
        assert_eq!(told[5], (JocGroup::Carries, Some(JocChange::Starts)));
        assert_eq!(told[6], (JocGroup::Lost, None));
    }

    #[test]
    fn a_count_decides_where_nothing_was_declared() {
        let undeclared = JocSeen {
            declares: false,
            ..JOC
        };
        let mut groups = vec![undeclared.clone()];
        groups.extend(vec![FLAT; 60]);
        let ended = told(&groups);
        let end = ended.iter().position(|t| t.1 == Some(JocChange::Ends));
        assert_eq!(end, Some(UNDECLARED_RUN as usize));
        assert!(ended[1..48].iter().all(|t| *t == (JocGroup::Lost, None)));
        // and starts again at every payload
        let mut groups = vec![undeclared.clone()];
        for _ in 0..3 {
            groups.extend(vec![FLAT; 47]);
            groups.push(undeclared.clone());
        }
        assert!(told(&groups).iter().all(|t| t.1.is_none()));
    }

    /// What an independent substream of this dialogue level states.
    fn stated(dialnorm: u8) -> Option<Stated> {
        let header = FrameHeader::parse(&[0x0B, 0x77, 0x04, 0xFF, 0x3F, 0x86, 0, 0]).unwrap();
        Some(Stated {
            header,
            bsmod: 0,
            dialnorm,
            downmix: None,
            metadata: (false, false),
            extension: None,
        })
    }

    /// A group without the dependent substream that carried the payloads: the
    /// independent one states another coding, or the substream is given a few
    /// groups, or it is there and declares nothing.
    #[test]
    fn a_carrier_that_is_not_there_is_judged_by_what_the_independent_substream_states() {
        let joc = JocSeen {
            carrier: Some(0),
            independent: stated(27),
            ..JOC
        };
        let away = |dialnorm| JocSeen {
            carrier: None,
            independent: stated(dialnorm),
            ..FLAT
        };
        let ends = |groups: &[JocSeen]| {
            let told = told(groups);
            told.iter().position(|t| t.1 == Some(JocChange::Ends))
        };
        let undeclared = JocSeen {
            declares: false,
            ..joc.clone()
        };
        for joc in [joc.clone(), undeclared] {
            assert_eq!(ends(&[joc.clone(), away(31)]), Some(1));
            let lost = vec![away(27); 3];
            assert_eq!(ends(&[&[joc.clone()][..], &lost].concat()), Some(3));
            let once = [&[joc.clone()][..], &lost[..2]].concat();
            let back = [&once[..], &once].concat();
            assert_eq!(ends(&back), None);
        }
        let there = JocSeen {
            carrier: Some(0),
            ..away(27)
        };
        assert_eq!(ends(&[joc, there]), Some(1));
    }

    /// A damaged frame does not change what the frames before it said: not
    /// where the payloads come, nor that they are declared, nor what the
    /// independent substream states.
    #[test]
    fn a_damaged_frame_with_a_payload_says_nothing_of_the_programme() {
        let joc = JocSeen {
            carrier: Some(0),
            independent: stated(27),
            ..JOC
        };
        let away = |dialnorm| JocSeen {
            independent: stated(dialnorm),
            ..FLAT
        };
        let beside = JocSeen {
            independent: None,
            ..joc.clone()
        };
        let damaged = JocSeen {
            carrier: None,
            declares: false,
            sound: false,
            ..joc.clone()
        };
        let ends = |groups: &[JocSeen]| {
            let told = told(groups);
            told.iter().position(|t| t.1 == Some(JocChange::Ends))
        };
        for between in [beside.clone(), damaged] {
            let lost = [joc.clone(), between.clone(), away(27), away(27)];
            assert_eq!(ends(&lost), None);
            assert_eq!(ends(&[joc.clone(), between, away(31)]), Some(2));
        }
        // nothing was stated yet: only the groups without it say so
        assert_eq!(ends(&[beside, away(31), away(31), away(31)]), Some(3));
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
            ..changed.clone()
        };
        let told = told(&[JOC, damaged, JOC, changed.clone(), changed, FLAT, JOC]);
        let changes: Vec<_> = told.iter().map(|t| t.1).collect();
        assert_eq!(changes[..3], [None; 3]);
        assert_eq!(changes[3], Some(JocChange::Layout(SHAPE, other)));
        assert_eq!(changes[4], None);
        assert_eq!(changes[5], Some(JocChange::Ends));
        assert_eq!(changes[6], Some(JocChange::Layout(other, SHAPE)));
    }

    /// Channels joined behind objects can have a dependent substream where the
    /// objects had none: the substream that declared them is there and no
    /// longer does.
    #[test]
    fn a_dependent_substream_beside_the_one_that_declared_the_objects_is_no_other_carrier() {
        let seven = JocSeen {
            carrier: Some(0),
            ..FLAT
        };
        assert_eq!(
            told(&[JOC, seven])[1],
            (JocGroup::Channels, Some(JocChange::Ends))
        );
    }

    #[test]
    fn a_payload_that_does_not_read_neither_ends_nor_begins_the_objects() {
        let unread = JocSeen {
            shape: None,
            used: false,
            ..JOC
        };
        let told = told(&[JOC, unread.clone(), FLAT, unread, JOC]);
        assert_eq!(told[1], (JocGroup::Carries, None));
        assert_eq!(told[3], (JocGroup::Channels, None));
        assert_eq!(told[4], (JocGroup::Carries, Some(JocChange::Starts)));
    }

    /// A payload whose extension is reserved is not used, and says what it is
    /// laid out for.
    #[test]
    fn a_reserved_payload_has_a_layout_and_begins_no_objects() {
        let other = JocShape {
            dmx_config: 0,
            ..SHAPE
        };
        let reserved = JocSeen {
            shape: Some(other),
            used: false,
            ..JOC
        };
        let told = told(&[reserved.clone(), JOC, reserved.clone(), JOC, FLAT, reserved]);
        assert_eq!(told[1].1, Some(JocChange::Layout(other, SHAPE)));
        // the matrices of the group before hold in its place
        assert_eq!(told[2], (JocGroup::Carries, None));
        assert_eq!(told[3], (JocGroup::Carries, None));
        assert_eq!(told[5], (JocGroup::Channels, None));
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

    /// A channel the programme was not laid out for is the one the last
    /// substream has, as the programme takes it, but for a concealed one.
    #[test]
    fn r20_p7_a_channel_beside_the_layout_is_that_of_its_substreams() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        );
        let mut decoder = oadec_eac3::ProgramDecoder::new(oadec_eac3::Options::default());
        let source = crate::source::Source::file(std::path::Path::new(path));
        crate::eac3::for_each_frame(&source, |_, bytes, header| {
            Ok(decoder.push(bytes, header).map(drop)?)
        })
        .unwrap();
        let mut frame = decoder.pop().unwrap();
        let all = frame.layout.channels.clone();
        assert!(is_made_of(&frame, &all));
        assert!(!is_made_of(&frame, &all[..7]));
        let loc = ChannelLoc::Ls;
        let coded = |frame: &ProgramFrame, part: usize| {
            let part = &frame.parts[part];
            let at = part.locations.iter().position(|own| *own == loc).unwrap();
            part.decoded.pcm[at].clone()
        };
        let own = channel_of(&frame, loc).unwrap().to_vec();
        assert!(own == coded(&frame, 1) && own != coded(&frame, 0));
        frame.layout.channels = vec![ChannelLoc::L, ChannelLoc::R];
        assert!(channel_of(&frame, loc).unwrap() == own);
        frame.parts[1].decoded.crc_concealed = true;
        assert!(channel_of(&frame, loc).unwrap() == coded(&frame, 0));
        // one no other substream has is what it is
        assert!(channel_of(&frame, ChannelLoc::Lrs).is_some());
        assert!(channel_of(&frame, ChannelLoc::Cs).is_none());
    }
}
