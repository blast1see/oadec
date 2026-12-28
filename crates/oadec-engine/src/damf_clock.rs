//! The TrueHD object clock, with bounded segment replay for ambiguous headers.

use anyhow::{Result, bail};
use oadec_truehd::segment::TERMINATOR;
use oadec_truehd::{
    AccessUnit, ParserState, RestartHeader, SampleBuffer, Segment, StreamConfig, StreamTiming,
    TimingModel, Unit,
};

use crate::burst::{Places, restarts_of};
use crate::decode::{gap_samples, segment_checks, source_of};
use crate::integrity::{Missing, MissingBasis};
use crate::missing::{self, MissingList};

#[derive(Default)]
pub(super) struct Clock {
    timing: Option<TimingModel>,
    previous_segments: Vec<u8>,
    previous_ends: Vec<u16>,
    units: u64,
    given: u64,
    bytes: u64,
    channels: Option<u8>,
    replay: Replay,
    damaged: [bool; 4],
    pub(super) concealed: u64,
    pub(super) checksum_faults: u64,
    /// Samples of a whole access unit.
    per_unit: u64,
    /// Samples given so far, silence among them.
    position: u64,
    /// Where access units are missing.
    pub(super) missing: MissingList,
    /// The stretches that rest on access units which are missing.
    pub(super) suspect: Places,
    /// The invalid branches of the configurations before this one.
    invalid_before: u64,
}

pub(super) struct Span {
    pub(super) before: u64,
    pub(super) samples: u64,
    pub(super) late_channel_change: bool,
}

impl Clock {
    /// The jumps of the timing that are no valid seamless branch, which the
    /// checks of `verify` count beside a decode that has audio.
    pub(super) fn invalid_branches(&self) -> u64 {
        let here = self
            .timing
            .as_ref()
            .map_or(0, TimingModel::invalid_branches);
        self.invalid_before + here as u64
    }

    pub(super) fn begin_again(&mut self) {
        self.invalid_before = self.invalid_branches();
        self.timing = None;
        self.channels = None;
        self.replay.reset();
        self.damaged.fill(false);
        self.suspect.close();
    }

    /// Advance past a framed unit whose directory could not be read.
    pub(super) fn lost(&mut self, unit: &Unit) {
        self.damaged.fill(true);
        self.replay.reset();
        self.previous_segments.clear();
        self.previous_ends.clear();
        if self.given != 0 && unit.gap_before.is_some() {
            // it has no restart header that says what was in the bytes
            self.missing.push(Missing {
                byte_offset: unit.offset,
                sample: Some(self.position),
                samples: None,
                filled: false,
                unfilled: None,
                basis: MissingBasis::SkippedBytes,
            });
        }
        self.given += 1;
        self.concealed += 1;
        self.position += self.per_unit;
        self.suspect.pass(self.per_unit);
        if let Some(timing) = &mut self.timing {
            if let Some(header) = unit.bytes.get(..4) {
                let length_words = u16::from_be_bytes([header[0], header[1]]) & 0xfff;
                let input_timing = u16::from_be_bytes([header[2], header[3]]);
                timing.begin_unread_unit(input_timing, u32::from(length_words));
            }
            timing.end_unit();
        }
    }

    /// Count the failed segment checks of a unit between two object sets,
    /// which has no place on the clock.
    pub(super) fn check_segments(&mut self, unit: &Unit, au: &AccessUnit) {
        for (i, entry) in au.directory.iter().enumerate() {
            let sound = segment_checks(&unit.bytes[au.segment_range(i)], entry.crc_present);
            self.checksum_faults += u64::from(!sound);
        }
    }

    pub(super) fn take(
        &mut self,
        unit: &Unit,
        au: &AccessUnit,
        config: &StreamConfig,
        keep_duplicates: bool,
    ) -> Result<Option<Span>> {
        if let Some(ms) = &au.major_sync {
            let next = StreamTiming::new(ms, config);
            match &mut self.timing {
                Some(timing) => timing.update_config(next),
                timing @ None => *timing = Some(TimingModel::new(next)),
            }
        }
        let Some(timing) = &mut self.timing else {
            bail!("no timing before the first major sync");
        };
        let top = source_of(config, 3);
        let Some(entry) = au.directory.get(top) else {
            bail!(
                "the object presentation has no segment at byte {}",
                unit.offset
            );
        };
        let segment = &unit.bytes[au.segment_range(top)];
        let mask = config.presentations.mask(top);
        let mut concealed = false;
        for (i, entry) in au.directory.iter().enumerate() {
            let sound = segment_checks(&unit.bytes[au.segment_range(i)], entry.crc_present);
            self.checksum_faults += u64::from(!sound);
            if mask & (1 << i) != 0 {
                // A damaged substream stays silent up to its next restart.
                self.damaged[i] = !sound || (self.damaged[i] && entry.restart_nonexistent);
                concealed |= self.damaged[i];
            }
        }
        let waiting = self.damaged[top] && entry.restart_nonexistent;
        let first = (!waiting)
            .then(|| RestartHeader::peek(segment, config, top))
            .flatten();
        if first.is_some() {
            self.replay.start();
        }
        let visible_channels = first.as_ref().map(|h| h.max_matrix_chan).or(self.channels);
        let late_restart = first.is_none() && !entry.restart_nonexistent;
        let parsed = if self.damaged[top] {
            self.replay.reset();
            None
        } else if late_restart || looks_like_trim(segment, entry.crc_present) {
            let parsed = self.replay.read(segment, config, top, entry.crc_present);
            if !parsed.as_ref().is_some_and(Segment::is_sound) {
                self.damaged[top] = true;
                concealed = true;
            }
            parsed
        } else {
            self.replay.keep(segment, config, top, entry.crc_present);
            None
        };
        let trim = parsed
            .as_ref()
            .and_then(|seg| seg.terminator)
            .filter(|t| t.zero_samples_indicated);
        // A concealed unit keeps its entire length, even with a sound
        // terminator in a different substream.
        let trimmed = if !concealed {
            trim.map_or(0, |t| t.zero_samples)
        } else {
            0
        };

        timing.begin_unit(au.header.input_timing, u32::from(au.header.length_words));
        let late = timing.late_arrival().is_some();
        for i in 0..top {
            if let Some(header) = RestartHeader::peek(&unit.bytes[au.segment_range(i)], config, i) {
                timing.restart_header(i, header.output_timing);
            }
        }
        self.per_unit = u64::from(config.samples_per_au);
        let mut top_timing = None;
        if let Some(parsed) = parsed {
            for header in parsed.blocks.into_iter().filter_map(|block| block.restart) {
                top_timing = Some(timing.restart_header(top, header.output_timing));
                self.channels = Some(header.max_matrix_chan);
            }
        } else if let Some(header) = first {
            top_timing = Some(timing.restart_header(top, header.output_timing));
            self.channels = Some(header.max_matrix_chan);
        }
        let late_channel_change = visible_channels.is_some() && self.channels != visible_channels;
        timing.end_unit();
        let branch = timing.unit_branch();

        let segments = &unit.bytes[au.segments_start..au.segments_end()];
        let repeated = if keep_duplicates {
            false
        } else {
            let ends = au.directory.iter().map(|e| e.end_ptr_words);
            let repeated = !concealed
                && top_timing.is_some_and(|restart| restart.duplicate_timing)
                && segments == self.previous_segments
                && ends.clone().eq(self.previous_ends.iter().copied());
            self.previous_segments.clear();
            self.previous_segments.extend_from_slice(segments);
            self.previous_ends.clear();
            self.previous_ends.extend(ends);
            repeated
        };
        let before = match (unit.gap_before, top_timing.and_then(|r| r.output_delta)) {
            (Some(gap), Some(delta)) if self.given != 0 => gap_samples(
                delta,
                gap.bytes,
                self.bytes as f64 / self.units as f64,
                u32::from(config.samples_per_au),
            )
            .unwrap_or_default(),
            _ => 0,
        };
        if self.given != 0
            && let Some((samples, basis)) = missing::before_unit(
                unit.gap_before.map(|gap| gap.bytes),
                top_timing.and_then(|r| r.output_delta),
                branch,
                self.bytes as f64 / self.units as f64,
                u32::from(config.samples_per_au),
            )
        {
            self.missing.push(Missing {
                byte_offset: unit.offset,
                sample: Some(self.position + before),
                samples,
                filled: before > 0 && samples.is_some(),
                unfilled: None,
                basis,
            });
        }
        self.given += 1;
        if concealed {
            self.concealed += 1;
        } else {
            self.units += 1;
            self.bytes += unit.bytes.len() as u64;
        }
        let samples = if repeated {
            0
        } else {
            u64::from(config.samples_per_au.saturating_sub(trimmed))
        };
        // a unit without a restart header has no silence before it
        let at = (unit.offset, Some(self.position));
        self.suspect.take(late, restarts_of(au), mask, at, samples);
        if repeated && before == 0 {
            return Ok(None);
        }
        self.position += before + samples;
        Ok(Some(Span {
            before,
            samples,
            late_channel_change,
        }))
    }
}

fn looks_like_trim(segment: &[u8], crc_present: bool) -> bool {
    let Some(end) = segment.len().checked_sub(usize::from(crc_present) * 2) else {
        return false;
    };
    if end < 4 {
        return false;
    }
    let bytes = segment[end - 4..end].try_into().expect("four footer bytes");
    let word = u32::from_be_bytes(bytes);
    word >> 14 == TERMINATOR && word & (1 << 13) != 0
}

/// The maximum major sync interval, also checked by the stream scanner.
/// Only the object segment of each preceding unit is retained. The unit
/// under inspection is borrowed, including at the end of a full interval.
const REPLAY_UNITS: usize = 128;

struct SavedSegment {
    end: usize,
    config: StreamConfig,
    crc_present: bool,
}

#[derive(Default)]
struct Replay {
    bytes: Vec<u8>,
    segments: Vec<SavedSegment>,
    anchored: bool,
    // A later-block restart does not let us begin parsing at its unit's
    // start. Save the state already reached by reading that whole unit.
    checkpoint: Option<Box<ParserState>>,
}

impl Replay {
    fn reset(&mut self) {
        self.bytes.clear();
        self.segments.clear();
        self.anchored = false;
        self.checkpoint = None;
    }

    fn start(&mut self) {
        self.reset();
        self.anchored = true;
    }

    fn keep(&mut self, bytes: &[u8], config: &StreamConfig, top: usize, crc_present: bool) {
        if self.segments.len() == REPLAY_UNITS {
            // A missing restart cannot grow the buffer. Keep just the
            // parser state reached at the end of the buffered interval.
            self.checkpoint = self.advance(top);
            self.anchored = self.checkpoint.is_some();
            self.bytes.clear();
            self.segments.clear();
        }
        if self.anchored {
            self.bytes.extend_from_slice(bytes);
            self.segments.push(SavedSegment {
                end: self.bytes.len(),
                config: config.clone(),
                crc_present,
            });
        }
    }

    fn advance(&mut self, top: usize) -> Option<Box<ParserState>> {
        let mut state = match self.checkpoint.take() {
            Some(state) => state,
            None => Box::new(ParserState::new(&self.segments.first()?.config)),
        };
        let mut samples = SampleBuffer::default();
        let mut start = 0;
        for saved in &self.segments {
            state.update(&saved.config);
            Segment::parse(
                &self.bytes[start..saved.end],
                &mut state,
                top,
                saved.crc_present,
                &mut samples,
            )
            .ok()
            .filter(Segment::is_sound)?;
            start = saved.end;
        }
        Some(state)
    }

    fn read(
        &mut self,
        bytes: &[u8],
        config: &StreamConfig,
        top: usize,
        crc_present: bool,
    ) -> Option<Segment> {
        let state = if self.segments.is_empty() && self.checkpoint.is_none() {
            Some(Box::new(ParserState::new(config)))
        } else {
            self.advance(top)
        };
        self.reset();
        let mut state = state?;
        state.update(config);
        let parsed = Segment::parse(
            bytes,
            &mut state,
            top,
            crc_present,
            &mut SampleBuffer::default(),
        )
        .ok();
        if parsed.as_ref().is_some_and(Segment::is_sound) {
            self.anchored = true;
            self.checkpoint = Some(state);
        }
        parsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_retains_at_most_one_major_sync_interval() {
        let config = StreamConfig {
            format_sync: 0,
            substreams: 4,
            flags: 0,
            sampling_frequency: 48_000,
            samples_per_au: 40,
            substream_info: 0,
            extended_substream_info: 0,
            presentations: oadec_truehd::PresentationMap::from_substream_info(0, 0),
        };
        let mut replay = Replay::default();
        replay.start();
        for _ in 0..REPLAY_UNITS {
            replay.keep(&[0; 16], &config, 3, false);
        }
        assert_eq!(replay.segments.len(), REPLAY_UNITS);
        assert_eq!(replay.bytes.len(), REPLAY_UNITS * 16);
        replay.keep(&[0; 16], &config, 3, false);
        assert!(replay.segments.is_empty() && replay.bytes.is_empty());
        assert!(replay.read(&[0; 16], &config, 3, false).is_none());
        replay.start();
        replay.keep(&[0; 16], &config, 3, false);
        assert_eq!(replay.segments.len(), 1);
    }

    #[test]
    fn a_change_ends_a_stretch_whatever_substreams_it_waited_for() {
        let mut clock = Clock::default();
        clock.suspect.take(true, 0, 0b1111, (7, Some(0)), 40);
        clock.begin_again();
        // an object presentation of fewer substreams
        clock.suspect.take(false, 0b1011, 0b1011, (8, Some(40)), 40);
        let places = clock.suspect.end();
        assert_eq!((places.count(), places.kept()[0].samples), (1, 40));
    }
}
