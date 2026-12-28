//! Sections of a stream decoded apart from what comes before them, so that
//! several can be decoded at once and their units then taken in order.
//!
//! A restart header sets everything a substream carries but the samples of
//! the unit in progress ([`SubstreamDecoder::restart`], and the test
//! `a_restart_header_sets_everything_a_substream_carries`), so a run of
//! access units that opens with a major sync and a restart of every
//! substream its presentation reads can be decoded from nothing. That is a
//! [`Section`]. What such a decode cannot know is what reads across its
//! first unit: the lossless check word of the restart section before it, the
//! timing, the branches and the duplicates, the damage still waited out, the
//! counters and the configuration in force. None of it is in a section. A
//! decoder that is given one ([`Decoder::give`](super::Decoder::give)) takes
//! every unit through the steps of its own decode, in order, and only the
//! reading of the segments -- the parsing, the recorrelation and the
//! matrices -- is the section's.
//!
//! A section holds sound units only. One with a fault of any kind, a change
//! of the configuration or of the channels, or a restart that is not where
//! streams have it is not made at all ([`Section::decode`] gives `None`),
//! and the decoder reads those units itself, as it reads every unit it is
//! given no section for.

use std::sync::Arc;

use super::{DecodeStats, Engine, SubstreamDecoder, assignment_changes, on_block};
use crate::au::{AccessUnit, StreamConfig};
use crate::extract::Unit;
use crate::restart::RestartHeader;
use crate::segment::Segment;
use crate::state::{MAX_CHANNELS, ParserState, SYNC_A};
use crate::sync::MajorSync;
use crate::timing::StreamTiming;

/// What the reading of one access unit came to.
#[derive(Debug, Clone)]
pub(super) struct Read {
    /// The unit as it parses and the configuration in force after it, until
    /// they are taken.
    pub(super) parsed: Option<(AccessUnit, StreamConfig)>,
    /// The extra data of the unit passes every check `verify` makes of it.
    pub(super) extra_sound: bool,
    /// The restart header each substream that restarts opens with, in
    /// the order of the substreams.
    restarts: Vec<(usize, RestartHeader)>,
    /// The lossless check word of the unit, the bits its outputs use and
    /// those they may use.
    lossless: u32,
    output_bits: u32,
    max_bits: u8,
    zero_samples: usize,
    matrix_bypass_outputs: u64,
}

/// A run of access units of a stream, decoded for one presentation from the
/// major sync and the restart headers it opens with; see the module.
#[derive(Debug, Clone)]
pub struct Section {
    units: Arc<[Unit]>,
    /// One for each unit, until a decoder takes it.
    reads: Vec<Option<Read>>,
    /// The output rows of every unit, one after another.
    rows: Vec<[i32; MAX_CHANNELS]>,
    /// What decoded them, as the last unit left it.
    engine: Engine,
    /// The channels each substream wrote, a bit each.
    wrote: [u16; 4],
    /// Units a decoder has taken.
    taken: usize,
}

impl Section {
    /// Decodes `units`, consecutive access units of a stream, for
    /// `presentation`. `None` when they cannot be decoded apart from the
    /// units before them, or when anything is wrong in them: a decoder then
    /// decodes them itself.
    ///
    /// `spent` is a section no longer needed
    /// ([`Decoder::spent`](super::Decoder::spent)), whose memory this one
    /// takes.
    #[must_use]
    pub fn decode(
        units: Arc<[Unit]>,
        presentation: usize,
        spent: Option<Box<Self>>,
    ) -> Option<Box<Self>> {
        let (au, config) = AccessUnit::parse(&units.first()?.bytes, None).ok()?;
        let sync = au.major_sync.as_ref()?;
        let mut section = match spent {
            Some(mut spent) if spent.engine.lanes[0].presentation == presentation => {
                spent.engine.begin_apart(sync, &config)?;
                spent.reads.clear();
                spent.rows.clear();
                spent.wrote = [0; 4];
                spent.taken = 0;
                spent.units = units;
                spent
            }
            _ => Box::new(Self {
                engine: Engine::new(sync, &[presentation]).ok()?,
                units,
                reads: Vec::new(),
                rows: Vec::new(),
                wrote: [0; 4],
                taken: 0,
            }),
        };
        let Self {
            units,
            reads,
            rows,
            engine,
            wrote,
            ..
        } = &mut *section;
        if !engine.lanes[0].reads(engine.lanes[0].top) {
            // The major sync gives the presentation substreams without the
            // top one, whose matrices it is all the same: no restart header
            // of it is asked for, so the samples hang on what came before.
            return None;
        }
        let spa = engine.samples_per_au;
        reads.reserve(units.len());
        rows.reserve(units.len() * spa);
        let mut first = Some((au, config));
        for unit in units.iter() {
            let opens = first.is_some();
            let (au, config) = match first.take() {
                Some(parsed) => parsed,
                None => AccessUnit::parse(&unit.bytes, Some(&engine.config)).ok()?,
            };
            reads.push(Some(engine.read_apart(
                &unit.bytes,
                au,
                config,
                opens,
                wrote,
            )?));
            rows.extend_from_slice(&engine.lanes[0].output[..spa]);
        }
        Some(section)
    }

    /// The memory a section takes for each unit of `samples_per_au` samples,
    /// beside the unit's own bytes: its output rows and what the decode takes
    /// of it.
    #[must_use]
    pub const fn bytes_a_unit(samples_per_au: usize) -> usize {
        samples_per_au * size_of::<[i32; MAX_CHANNELS]>() + size_of::<Option<Read>>()
    }

    /// Where the first unit begins in the stream.
    #[must_use]
    pub fn offset(&self) -> u64 {
        self.units[0].offset
    }

    /// Every unit was taken.
    pub(super) fn is_spent(&self) -> bool {
        self.taken == self.units.len()
    }

    /// The output rows from row `at`.
    pub(super) fn rows_from(&self, at: usize) -> &[[i32; MAX_CHANNELS]] {
        &self.rows[at..]
    }
}

/// Whether `a` and `b` are the same bytes, which the same memory is.
fn same(a: &[u8], b: &[u8]) -> bool {
    core::ptr::eq(a, b) || a == b
}

impl Engine {
    /// An engine of one presentation starts again from nothing at `sync`.
    /// `None` when its configuration does not carry the presentation.
    fn begin_apart(&mut self, sync: &MajorSync, config: &StreamConfig) -> Option<()> {
        self.config = config.clone();
        self.samples_per_au = usize::from(config.samples_per_au);
        self.parser = ParserState::new(config);
        self.parser.set_channel_meaning(sync);
        for sub in &mut self.sub {
            // a restart header sets the rest; the samples it does not are
            // written before they are read, or the section is not made
            sub.active = false;
        }
        self.sync = sync.clone();
        let lane = &mut self.lanes[0];
        lane.follow(config, StreamTiming::new(sync, config));
        (!lane.gone).then_some(())
    }

    /// Reads `unit` for the one presentation of an engine that decodes a
    /// section; `opens` for its first. `None` for anything but a sound unit
    /// that goes on as the ones before it.
    fn read_apart(
        &mut self,
        unit: &[u8],
        au: AccessUnit,
        config: StreamConfig,
        opens: bool,
        wrote: &mut [u16; 4],
    ) -> Option<Read> {
        let top = self.lanes[0].top;
        if let Some(sync) = &au.major_sync
            && !opens
        {
            if self.config.incompatible_with(&config).is_some()
                || assignment_changes(&self.sync, sync, top)
            {
                return None;
            }
            self.parser.update(&config);
            self.parser.set_channel_meaning(sync);
            self.config = config.clone();
            self.sync = sync.clone();
        }
        let channels = self.sub[top].max_matrix_chan;
        let spa = self.samples_per_au;
        let mut restarts = Vec::new();
        self.lanes[0].matrix_bypass_outputs = 0;
        for (i, wrote) in wrote.iter_mut().enumerate().take(top + 1) {
            if !self.lanes[0].reads(i) {
                continue;
            }
            let entry = au.directory.get(i)?;
            if entry.restart_nonexistent && !self.parser.substream[i].restart_seen {
                return None;
            }
            let bytes = unit.get(au.segment_range(i))?;
            self.sub[i].decoded = 0;
            self.sub[i].zero_samples = 0;
            let (sub, lanes) = (&mut self.sub, &mut self.lanes);
            let segment = Segment::parse_with(
                bytes,
                &mut self.parser,
                i,
                entry.crc_present,
                &mut self.buffers[i],
                |block, state, buf| on_block(sub, lanes, 1, spa, i, block, state, buf),
            )
            .ok()?;
            if !segment.is_sound() {
                return None;
            }
            if let Some(t) = segment.terminator
                && t.zero_samples_indicated
            {
                self.sub[i].zero_samples = usize::from(t.zero_samples);
            }
            for (k, block) in segment.blocks.into_iter().enumerate() {
                if let Some(header) = block.restart {
                    if k > 0 {
                        // its check word is of the blocks before it, in this
                        // unit too, and a section tells a header before them
                        return None;
                    }
                    let sd = &self.sub[i];
                    *wrote |= columns(sd.min_chan, sd.max_chan);
                    restarts.push((i, header));
                }
            }
        }
        if !restarts.is_empty() && !self.matrices_read_what_is_written() {
            return None;
        }
        let sd = &self.sub[top];
        if !opens && sd.max_matrix_chan != channels {
            return None;
        }
        let extra_sound = au.extra.as_ref().is_none_or(|extra| {
            // every check that fails is noted
            let mut stats = DecodeStats::default();
            stats.take_extra(0, extra);
            stats.first_problem.is_none()
        });
        let lane = &self.lanes[0];
        Some(Read {
            extra_sound,
            restarts,
            lossless: lane.lossless_au,
            output_bits: lane.output_bits,
            max_bits: sd.max_bits,
            zero_samples: sd.zero_samples,
            matrix_bypass_outputs: lane.matrix_bypass_outputs,
            parsed: Some((au, config)),
        })
    }

    /// Whether the substreams of the presentation code every channel its
    /// matrices read. A channel none codes keeps what the matrices left in it
    /// a unit before, which a section does not know of its first.
    fn matrices_read_what_is_written(&self) -> bool {
        let lane = &self.lanes[0];
        let coded = (0..=lane.top)
            .filter(|&i| lane.reads(i))
            .map(|i| columns(self.sub[i].min_chan, self.sub[i].max_chan))
            .fold(0, |all, some| all | some);
        let read = columns(0, self.sub[lane.top].max_matrix_chan);
        coded & read == read
    }

    /// Takes `section` for the units to come.
    pub(super) fn give(&mut self, section: Box<Section>) {
        self.leave();
        let for_this = matches!(&self.lanes[..], [lane]
            if lane.presentation == section.engine.lanes[0].presentation);
        if for_this {
            self.section = Some(section);
        } else {
            self.spent = Some(section);
        }
    }

    /// No unit of a section is left to take.
    pub(super) fn wants_section(&self) -> bool {
        self.section.as_ref().is_none_or(|s| s.is_spent())
    }

    /// What the section in hand read of `unit`, where `unit` is the next of
    /// its units. Any other unit leaves the section.
    pub(super) fn read_ahead(&mut self, unit: &[u8]) -> Option<Read> {
        self.lent = None;
        let section = self.section.as_mut()?;
        let k = section.taken;
        // What opens a major sync is the pattern of the configuration in
        // force, and a section has none before its first.
        let opens_as_here = k > 0 || section.engine.config.format_sync == self.config.format_sync;
        let next = section
            .units
            .get(k)
            .is_some_and(|next| opens_as_here && same(&next.bytes, unit));
        let read = if next { section.reads[k].take() } else { None };
        if read.is_none() {
            self.leave();
        }
        read
    }

    /// Puts the section in hand away. One left part of the way has the state
    /// after its last unit and not after the last one taken, so the units
    /// taken are decoded again.
    fn leave(&mut self) {
        let Some(mut section) = self.section.take() else {
            return;
        };
        if section.taken > 0 && !section.is_spent() {
            let units: Arc<[Unit]> = section.units[..section.taken].into();
            let presentation = self.lanes[0].presentation;
            let Some(part) = Section::decode(units, presentation, Some(section)) else {
                return; // they were sound, and are
            };
            section = part;
            self.take_state(&mut section);
        }
        self.spent = Some(section);
    }

    /// Takes `read`, the next unit of the section in hand, as the reading of
    /// its segments would have left it. `false`, with nothing taken and the
    /// section put away, where the presentation does not read the unit as
    /// the section did: one the configuration took away, or one set up by a
    /// major sync that gave it other substreams.
    pub(super) fn take_read(&mut self, read: &Read) -> bool {
        let Some(mut section) = self.section.take() else {
            return false;
        };
        let (here, there) = (&self.lanes[0], &section.engine.lanes[0]);
        if !here.live() || here.top != there.top || here.substream_mask != there.substream_mask {
            self.section = Some(section);
            self.leave();
            return false;
        }
        let lane = &mut self.lanes[0];
        let top = lane.top;
        for (i, header) in &read.restarts {
            lane.damaged[*i] = false;
            lane.restart_header(*i, header);
        }
        lane.lossless_au = read.lossless;
        lane.lossless_accum ^= read.lossless;
        lane.output_bits = read.output_bits;
        lane.matrix_bypass_outputs = read.matrix_bypass_outputs;
        lane.end_of_top(top, read.max_bits);
        for i in (0..=top).filter(|&i| lane.reads(i)) {
            self.substream_decodes[i] += 1;
        }
        let sd = &mut self.sub[top];
        sd.active = true;
        sd.max_matrix_chan = section.engine.sub[top].max_matrix_chan;
        sd.zero_samples = read.zero_samples;
        self.lent = Some(section.taken * self.samples_per_au);
        section.taken += 1;
        if section.is_spent() {
            self.take_state(&mut section);
        }
        self.section = Some(section);
        true
    }

    /// Takes the state the substreams were in after the last unit of
    /// `section`: every cell its units wrote, and no other.
    fn take_state(&mut self, section: &mut Section) {
        let spa = self.samples_per_au;
        let from = &mut section.engine;
        let (lane, there) = (&mut self.lanes[0], &from.lanes[0]);
        for i in (0..=lane.top).filter(|&i| there.reads(i)) {
            core::mem::swap(&mut self.parser.substream[i], &mut from.parser.substream[i]);
            let (sd, theirs) = (&mut self.sub[i], &mut from.sub[i]);
            take_columns(
                &mut sd.recorrelated[..spa],
                &theirs.recorrelated[..spa],
                section.wrote[i],
            );
            take_all_but_samples(sd, theirs);
        }
        let sd = &self.sub[lane.top];
        let noise = if sd.sync_word == SYNC_A { 2 } else { 0 };
        for (row, theirs) in lane.rematrix[..spa].iter_mut().zip(&there.rematrix[..spa]) {
            let w = sd.max_matrix_chan + 1 + noise;
            row[..w].copy_from_slice(&theirs[..w]);
        }
        take_columns(
            &mut lane.output[..spa],
            &there.output[..spa],
            columns(0, sd.max_matrix_chan),
        );
        lane.widest = lane.widest.max(sd.max_matrix_chan + 1);
        lane.dither_seed = there.dither_seed;
        lane.dither_table = there.dither_table;
    }
}

/// Channels `lo..=hi`, a bit each.
fn columns(lo: usize, hi: usize) -> u16 {
    (lo..=hi).fold(0, |all, ch| all | 1 << ch)
}

/// Copies the channels of `which` from `from` to `to`, row by row.
fn take_columns(to: &mut [[i32; MAX_CHANNELS]], from: &[[i32; MAX_CHANNELS]], which: u16) {
    for (to, from) in to.iter_mut().zip(from) {
        for ch in 0..MAX_CHANNELS {
            if (which >> ch) & 1 == 1 {
                to[ch] = from[ch];
            }
        }
    }
}

/// Exchanges everything of two substreams but their sample rows.
fn take_all_but_samples(to: &mut SubstreamDecoder, from: &mut SubstreamDecoder) {
    core::mem::swap(to, from);
    core::mem::swap(&mut to.recorrelated, &mut from.recorrelated);
    core::mem::swap(&mut to.rows_before, &mut from.rows_before);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::{Decoder, MAX_SAMPLES_PER_AU, OnConfigChange};

    fn units_of(name: &str) -> Vec<Unit> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures")
            .join(name);
        let mut extractor = crate::extract::Extractor::new();
        extractor.push(&std::fs::read(&path).unwrap());
        let mut units = Vec::new();
        while let Some(unit) = extractor.next_unit().unwrap() {
            units.push(unit);
        }
        units.extend(extractor.finish().unwrap().0);
        units
    }

    fn decoder_at(unit: &Unit, presentation: usize) -> Decoder {
        let (au, _) = AccessUnit::parse(&unit.bytes, None).unwrap();
        Decoder::new(au.major_sync.as_ref().unwrap(), presentation).unwrap()
    }

    /// Everything an engine carries from one unit to the next, as it prints.
    /// The pattern names every field, so a field added to the engine does not
    /// compile here until it is put on one side or the other.
    fn carried(decoder: &Decoder) -> String {
        let Engine {
            config,
            parser,
            sub,
            samples_per_au,
            lanes,
            on_config_change,
            stops_apart,
            change,
            given,
            faults,
            substream_decodes,
            substream_faults,
            sync,
            prev_unit,
            prev_segments,
            // filled by the parse of a segment before anything reads them
            buffers: _,
            // what the test has one decoder of two use
            section: _,
            lent: _,
            spent: _,
        } = &decoder.engine;
        let mut sub = sub.clone();
        for sd in &mut sub {
            // set at the start of every unit, and written before they are
            // read in it
            sd.decoded = 0;
            *sd.rows_before = [[0; MAX_CHANNELS]; MAX_SAMPLES_PER_AU];
        }
        let mut lanes = lanes.clone();
        for lane in &mut lanes {
            // set at the start of every unit too
            (lane.peaks, lane.measured) = ([0.; MAX_CHANNELS], 0);
            lane.narrowest = MAX_CHANNELS;
        }
        format!(
            "{config:?}{parser:?}{sub:?}{samples_per_au}{lanes:?}{on_config_change:?}\
             {stops_apart}{change:?}{given}{faults:?}{substream_decodes:?}{substream_faults:?}\
             {sync:?}{prev_unit:?}{prev_segments:?}"
        )
    }

    /// A decoder that took a section is where one is that read its units:
    /// in every cell, at the end of the section and, left part of the way
    /// through it, at the next unit.
    #[test]
    fn a_section_taken_leaves_the_decoder_as_its_units_do() {
        for (name, presentations) in [
            ("authored-scene.mlp", 0..4),
            ("truehd-51-88k.thd", 0..2),
            ("mlp-51-96k.mlp", 0..2),
        ] {
            let mut units = units_of(name);
            units.truncate(300);
            let syncs: Vec<usize> = (1..units.len())
                .filter(|&k| units[k].has_major_sync)
                .collect();
            // the section begins at a major sync with units before it, where
            // the stream has one
            let from = syncs.first().copied().filter(|&k| k < 200).unwrap_or(0);
            let end = units.len().min(from + 50);
            for p in presentations {
                if AccessUnit::parse(&units[0].bytes, None)
                    .is_ok_and(|(_, config)| !config.has_presentation(p))
                {
                    continue;
                }
                for leave_at in [from + 1, from + 7, end - 1, end] {
                    let mut alone = decoder_at(&units[0], p);
                    let mut given = decoder_at(&units[0], p);
                    for unit in &units[..from] {
                        alone.decode(&unit.bytes).unwrap();
                        given.decode(&unit.bytes).unwrap();
                    }
                    given.give(Section::decode(units[from..end].into(), p, None).unwrap());
                    for unit in &units[from..leave_at] {
                        alone.decode(&unit.bytes).unwrap();
                        given.decode(&unit.bytes).unwrap();
                        assert!(given.engine.lent.is_some(), "{name} {p}: not taken");
                    }
                    given.engine.leave();
                    assert!(given.wants_section());
                    assert!(
                        carried(&alone) == carried(&given),
                        "{name}, presentation {p}, left at {leave_at} of {from}..{end}"
                    );
                }
            }
        }
    }

    /// The memory of a section done with makes the next one, and nothing of
    /// what it held shows in it, whatever stream that was.
    #[test]
    fn a_section_in_spent_memory_is_the_one_in_new() {
        for (before, name) in [
            ("truehd-51-88k.thd", "authored-scene.mlp"),
            // five channels after six
            ("truehd-51-88k.thd", "mlp-41-48k.mlp"),
        ] {
            let units = units_of(name);
            let other = units_of(before);
            let spent = Section::decode(other[..].into(), 1, None).unwrap();
            let held = spent.rows.as_ptr();
            let again = Section::decode(units[..40].into(), 1, Some(spent)).unwrap();
            assert_eq!(again.rows.as_ptr(), held, "new memory");
            let new = Section::decode(units[..40].into(), 1, None).unwrap();
            // the cells past the channels are nobody's
            let channels = new.engine.sub[1].max_matrix_chan + 1;
            assert_eq!(again.rows.len(), new.rows.len());
            for (row, want) in again.rows.iter().zip(&new.rows) {
                assert_eq!(row[..channels], want[..channels], "{name}");
            }
            assert_eq!(format!("{:?}", again.reads), format!("{:?}", new.reads));
            assert_eq!(again.wrote, new.wrote);
            assert_eq!(again.taken, 0);
        }
    }

    /// What a section is counted to take for each unit is what it takes: a
    /// row of sixteen channels of four bytes for every sample, worked out by
    /// hand at each rate, and what the decode keeps of the unit.
    #[test]
    fn a_section_takes_what_it_is_counted_to_take() {
        let read = size_of::<Option<Read>>();
        assert_eq!(Section::bytes_a_unit(0), read);
        for (samples, rows) in [(40, 2560), (80, 5120), (160, 10_240)] {
            assert_eq!(Section::bytes_a_unit(samples), rows + read, "{samples}");
        }
        for (name, samples) in [
            ("authored-scene.mlp", 40),
            ("truehd-51-88k.thd", 80),
            ("truehd-20-192k.thd", 160),
        ] {
            let units = units_of(name);
            let n = units.len().min(64);
            let section = (1..4)
                .rev()
                .find_map(|p| Section::decode(units[..n].into(), p, None))
                .unwrap();
            assert_eq!(section.engine.samples_per_au, samples, "{name}");
            let took = section.rows.capacity() * size_of::<[i32; MAX_CHANNELS]>()
                + section.reads.capacity() * size_of::<Option<Read>>();
            assert_eq!(took, n * Section::bytes_a_unit(samples), "{name}");
        }
    }

    /// A channel no substream codes keeps what the matrices made of it in the
    /// unit before, which a section does not know: none is made. Here the
    /// presentation is told not to read the substream that codes the first
    /// two.
    #[test]
    fn no_section_reads_a_channel_nobody_codes() {
        let units = units_of("authored-scene.mlp");
        let unit = &units[0].bytes;
        let (au, config) = AccessUnit::parse(unit, None).unwrap();
        let mut engine = Engine::new(au.major_sync.as_ref().unwrap(), &[3]).unwrap();
        for (mask, stands) in [(0b1111, true), (0b1110, false)] {
            engine.begin_apart(au.major_sync.as_ref().unwrap(), &config);
            engine.lanes[0].substream_mask = mask;
            let read = engine.read_apart(unit, au.clone(), config.clone(), true, &mut [0; 4]);
            assert_eq!(read.is_some(), stands, "substreams {mask:04b}");
        }
    }

    /// A change of the configuration, and one a decoder follows, ends a
    /// section before it.
    #[test]
    fn no_section_holds_a_change_of_configuration() {
        let mut units = units_of("truehd-20-176k.thd");
        let more = units_of("truehd-20-192k.thd");
        assert!(Section::decode(units[..].into(), 0, None).is_some());
        let at = units.len();
        units.extend(more);
        assert!(Section::decode(units[..].into(), 0, None).is_none());
        let mut decoder = decoder_at(&units[0], 0);
        decoder.on_config_change(OnConfigChange::Continue);
        for unit in &units[..at] {
            decoder.decode(&unit.bytes).unwrap();
        }
        // and one that begins at the change is taken after it
        decoder.give(Section::decode(units[at..].into(), 0, None).unwrap());
        decoder.decode(&units[at].bytes).unwrap();
        assert!(decoder.config_change().is_some());
        assert!(decoder.engine.lent.is_some());
    }

    /// A restart header in the second block of a unit holds the check word of
    /// everything before it, the first block of its own unit too: the decode
    /// reads such a unit itself, and says the same of the word. Every word is
    /// tried, and one is the right one.
    #[test]
    fn a_late_restart_is_the_same_from_a_section() {
        use crate::block::tests::push_plain_block_header;
        use crate::restart::tests::push_restart_header_saying;
        use crate::testutil::{BitWriter, build_au, fbb_major_sync};
        /// `n` samples of two channels, of four bits each.
        fn push_samples(w: &mut BitWriter, n: usize) {
            for k in 0..n * 2 {
                w.push(4, (k * k * 5 + k / 3) as u64 % 16);
            }
        }
        fn ended(mut w: BitWriter) -> Vec<u8> {
            w.push(1, 1); // last_block_in_segment
            while !w.len.is_multiple_of(16) {
                w.push(1, 0);
            }
            w.bytes
        }
        let restart = |w: &mut BitWriter, output, word| {
            w.push(2, 0b11); // a block header, and a restart header in it
            push_restart_header_saying(w, SYNC_A, [0, 1, 1], false, output, word);
        };
        let mut right = 0;
        for word in 0..=u8::MAX {
            let mut first = BitWriter::default();
            restart(&mut first, 1000, 0);
            push_plain_block_header(&mut first, 40, 0, 1, 4);
            push_samples(&mut first, 40);
            let mut second = BitWriter::default();
            second.push(2, 0b10); // a block header, and no restart header
            push_plain_block_header(&mut second, 16, 0, 1, 4);
            push_samples(&mut second, 16);
            second.push(1, 0); // not the last block
            restart(&mut second, 1040, word);
            push_plain_block_header(&mut second, 24, 0, 1, 4);
            push_samples(&mut second, 24);
            let units: Vec<Unit> = [
                build_au(Some(&fbb_major_sync()), &[&ended(first)], &[], 0),
                build_au(None, &[&ended(second)], &[], 40),
            ]
            .into_iter()
            .enumerate()
            .map(|(k, bytes)| Unit {
                offset: k as u64,
                bytes,
                has_major_sync: k == 0,
                resynced: false,
                gap_before: None,
            })
            .collect();
            assert!(Section::decode(units[..1].into(), 0, None).is_some());
            let mut alone = decoder_at(&units[0], 0);
            let mut given = decoder_at(&units[0], 0);
            if let Some(section) = Section::decode(units[..].into(), 0, None) {
                given.give(section);
            }
            for unit in &units {
                let want = alone.decode(&unit.bytes).unwrap();
                assert_eq!(want.pcm, given.decode(&unit.bytes).unwrap().pcm);
            }
            let stats = alone.stats();
            assert_eq!(stats.lossless_checks, 1);
            right += usize::from(stats.lossless_mismatches == 0);
            assert_eq!(
                format!("{stats:?}"),
                format!("{:?}", given.stats()),
                "{word:#04x}"
            );
        }
        assert_eq!(right, 1, "check words that were the right one");
    }
}
