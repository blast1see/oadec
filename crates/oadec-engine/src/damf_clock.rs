//! The TrueHD object clock, with bounded segment replay for ambiguous headers.

use anyhow::{Result, bail};
use oadec_truehd::segment::TERMINATOR;
use oadec_truehd::{
    AccessUnit, ParserState, RestartHeader, SampleBuffer, Segment, StreamConfig, StreamTiming,
    TimingModel, Unit,
};

use crate::decode::{gap_samples, source_of};

#[derive(Default)]
pub(super) struct Clock {
    timing: Option<TimingModel>,
    previous_segments: Vec<u8>,
    previous_ends: Vec<u16>,
    units: u64,
    bytes: u64,
    channels: Option<u8>,
    replay: Replay,
    pub(super) footer_counts: FooterCounts,
}

#[derive(Debug, Default)]
pub(super) struct FooterCounts {
    pub(super) candidates: u64,
    pub(super) real: u64,
    pub(super) unread: u64,
}

pub(super) struct Span {
    pub(super) before: u64,
    pub(super) samples: u64,
    pub(super) late_channel_change: bool,
}

impl Clock {
    pub(super) fn begin_again(&mut self) {
        self.timing = None;
        self.channels = None;
        self.replay.reset();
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
        let first = RestartHeader::peek(segment, config, top);
        if first.is_some() {
            self.replay.start();
        }
        let visible_channels = first.as_ref().map(|h| h.max_matrix_chan).or(self.channels);
        let late_restart = first.is_none() && !entry.restart_nonexistent;
        let footer = looks_like_trim(segment, entry.crc_present);
        let parsed = if footer || late_restart {
            self.replay.read(segment, config, top, entry.crc_present)?
        } else {
            self.replay.keep(segment, config, entry.crc_present);
            None
        };
        if late_restart && !parsed.as_ref().is_some_and(|seg| seg.has_restart) {
            bail!(
                "the declared TrueHD restart at byte {} could not be read",
                unit.offset
            );
        }
        let trim = parsed
            .as_ref()
            .and_then(|seg| seg.terminator)
            .filter(|t| t.zero_samples_indicated);
        if footer {
            self.footer_counts.candidates += 1;
            self.footer_counts.real += u64::from(trim.is_some());
            self.footer_counts.unread += u64::from(parsed.is_none());
        }
        // A segment with a failed integrity check is concealed, which keeps
        // the entire unit. A sound terminator uses the decoder's saturating
        // subtraction, including when the signalled count fills the unit.
        let trimmed = if parsed.as_ref().is_some_and(Segment::is_sound) {
            trim.map_or(0, |t| t.zero_samples)
        } else {
            0
        };

        timing.begin_unit(au.header.input_timing, u32::from(au.header.length_words));
        for i in 0..top {
            if let Some(header) = RestartHeader::peek(&unit.bytes[au.segment_range(i)], config, i) {
                timing.restart_header(i, header.output_timing);
            }
        }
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

        let segments = &unit.bytes[au.segments_start..au.segments_end()];
        let repeated = if keep_duplicates {
            false
        } else {
            let ends = au.directory.iter().map(|e| e.end_ptr_words);
            let repeated = top_timing.is_some_and(|restart| restart.duplicate_timing)
                && segments == self.previous_segments
                && ends.clone().eq(self.previous_ends.iter().copied());
            self.previous_segments.clear();
            self.previous_segments.extend_from_slice(segments);
            self.previous_ends.clear();
            self.previous_ends.extend(ends);
            repeated
        };
        let before = match (unit.gap_before, top_timing.and_then(|r| r.output_delta)) {
            (Some(gap), Some(delta)) if self.units != 0 => gap_samples(
                delta,
                gap.bytes,
                self.bytes as f64 / self.units as f64,
                u32::from(config.samples_per_au),
            )
            .unwrap_or_default(),
            _ => 0,
        };
        self.units += 1;
        self.bytes += unit.bytes.len() as u64;
        if repeated && before == 0 {
            return Ok(None);
        }
        let samples = if repeated {
            0
        } else {
            u64::from(config.samples_per_au.saturating_sub(trimmed))
        };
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

    fn keep(&mut self, bytes: &[u8], config: &StreamConfig, crc_present: bool) {
        if self.segments.len() == REPLAY_UNITS {
            self.reset();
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

    fn read(
        &mut self,
        bytes: &[u8],
        config: &StreamConfig,
        top: usize,
        crc_present: bool,
    ) -> Result<Option<Segment>> {
        if !self.anchored {
            bail!(
                "the TrueHD object segment needs a restart within the previous {REPLAY_UNITS} access units"
            );
        }
        let mut state = self.checkpoint.take().unwrap_or_else(|| {
            let first = self.segments.first().map_or(config, |seg| &seg.config);
            Box::new(ParserState::new(first))
        });
        let mut samples = SampleBuffer::default();
        let mut start = 0;
        for saved in &self.segments {
            state.update(&saved.config);
            match Segment::parse(
                &self.bytes[start..saved.end],
                &mut state,
                top,
                saved.crc_present,
                &mut samples,
            ) {
                Ok(segment) if segment.is_sound() => {}
                _ => {
                    self.reset();
                    return Ok(None);
                }
            }
            start = saved.end;
        }
        state.update(config);
        let parsed = Segment::parse(bytes, &mut state, top, crc_present, &mut samples).ok();
        self.reset();
        if parsed.as_ref().is_some_and(Segment::is_sound) {
            self.anchored = true;
            self.checkpoint = Some(state);
        }
        Ok(parsed)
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
            replay.keep(&[0; 16], &config, false);
        }
        assert_eq!(replay.segments.len(), REPLAY_UNITS);
        assert_eq!(replay.bytes.len(), REPLAY_UNITS * 16);
        replay.keep(&[0; 16], &config, false);
        assert!(replay.segments.is_empty() && replay.bytes.is_empty());
        assert!(replay.read(&[0; 16], &config, 3, false).is_err());
        replay.start();
        replay.keep(&[0; 16], &config, false);
        assert_eq!(replay.segments.len(), 1);
    }
}
