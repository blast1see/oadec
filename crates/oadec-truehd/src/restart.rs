//! Restart headers: the decoder initialisation points of a substream.

use oadec_bits::{BitReader, CRC8_RESTART};

use crate::au::StreamConfig;
use crate::error::{Error, Result};
use crate::state::{MAX_CHANNELS, ParserState, SYNC_A, SYNC_B, SYNC_C};
use crate::sync::FLAG_HEAVY_DRC;

/// A parsed restart header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartHeader {
    /// `restart_sync_word` (0x31EA, 0x31EB or 0x31EC).
    pub sync_word: u16,
    /// `output_timing`.
    pub output_timing: u16,
    /// `min_chan`.
    pub min_chan: u8,
    /// `max_chan`.
    pub max_chan: u8,
    /// `max_matrix_chan`.
    pub max_matrix_chan: u8,
    /// `dither_shift`.
    pub dither_shift: u8,
    /// `dither_seed` (23 bits).
    pub dither_seed: u32,
    /// `max_shift`.
    pub max_shift: u8,
    /// `max_lsbs`.
    pub max_lsbs: u8,
    /// `max_bits`.
    pub max_bits: u8,
    /// `max_bits_repeat` (must equal `max_bits`).
    pub max_bits_repeat: u8,
    /// `error_protect`.
    pub error_protect: bool,
    /// `lossless_check`.
    pub lossless_check: u8,
    /// `hires_output_timing`.
    pub hires_output_timing: bool,
    /// The two bits after `hires_output_timing`, which nothing here reads.
    pub reserved_bits: u8,
    /// `heavy_drc_present` (only meaningful with flags bit 13).
    pub heavy_drc_present: bool,
    /// The bit that stands where `heavy_drc_present` would, in a stream whose
    /// flags do not announce heavy DRC.
    pub unannounced_heavy_drc_bit: bool,
    /// `heavy_drc_gain_update` (signed 9 bits) when present.
    pub heavy_drc_gain_update: Option<i16>,
    /// `heavy_drc_time_update` (3 bits) when present.
    pub heavy_drc_time_update: Option<u8>,
    /// The twelve bits that stand where the heavy DRC update would, when the
    /// header carries none.
    pub heavy_drc_unused: u16,
    /// `ch_assign` for channels 0..=max_matrix_chan.
    pub ch_assign: [u8; MAX_CHANNELS],
    /// CRC-8 read from the stream.
    pub crc: u8,
    /// Whether the computed CRC-8 matched.
    pub crc_ok: bool,
}

impl RestartHeader {
    /// Number of channels carrying residual samples, which may be zero.
    #[must_use]
    pub const fn coded_channels(&self) -> u8 {
        (self.max_chan + 1).saturating_sub(self.min_chan)
    }

    /// Parses a restart header at the reader position and re-initialises the
    /// substream state.
    pub fn parse(
        reader: &mut BitReader<'_>,
        state: &mut ParserState,
        substream: usize,
    ) -> Result<Self> {
        let (rh, crc_bit, computed) = Self::read(
            reader,
            state.fbb,
            state.substream_info,
            state.flags,
            substream,
        )?;
        let declared = state.declared_channels[substream];
        if rh.coded_channels() == 0 && declared != 0 && rh.max_matrix_chan + 1 != declared {
            return Err(Error::malformed(format!(
                "substream {substream}: empty channel range has {} matrix channels, but the presentation declares {declared}",
                rh.max_matrix_chan + 1
            )));
        }
        if let Some(sites) = state.crc_sites.as_mut() {
            // a repair is under way: it wants the place and the value, and
            // the header read on as it will be once the CRC is written
            sites.push(crate::repair::CrcSite {
                bit: crc_bit,
                value: computed,
            });
        } else if !rh.crc_ok {
            return Err(Error::malformed(format!(
                "restart header CRC mismatch in substream {substream}"
            )));
        }

        let ss = &mut state.substream[substream];
        ss.reset_for_restart();
        ss.restart_seen = true;
        ss.sync_word = rh.sync_word;
        ss.min_chan = usize::from(rh.min_chan);
        ss.max_chan = usize::from(rh.max_chan);
        ss.max_matrix_chan = usize::from(rh.max_matrix_chan);
        ss.dither_shift = rh.dither_shift;
        ss.dither_seed = rh.dither_seed;
        ss.max_shift = rh.max_shift;
        ss.max_lsbs = u32::from(rh.max_lsbs);
        ss.max_bits = rh.max_bits;
        ss.error_protect = rh.error_protect;
        ss.lossless_check = rh.lossless_check;
        ss.ch_assign = rh.ch_assign;
        Ok(rh)
    }

    /// The restart header a segment of `substream` opens with, read without
    /// touching any state: `None` unless its first block begins with one
    /// that reads whole and whose CRC holds. What a decoder asks of the
    /// header of an access unit before it decodes the unit: whether it
    /// changes the channels of a presentation under the configuration in
    /// force (round 8, K10).
    #[must_use]
    pub fn peek(segment: &[u8], config: &StreamConfig, substream: usize) -> Option<Self> {
        let mut reader = BitReader::new(segment);
        // `block_header_exists` and `restart_header_exists` (Block::parse)
        if !(reader.read_bool().ok()? && reader.read_bool().ok()?) {
            return None;
        }
        let fbb = config.format_sync == crate::sync::SYNC_FBB;
        let (rh, _, _) = Self::read(
            &mut reader,
            fbb,
            config.substream_info,
            config.flags,
            substream,
        )
        .ok()?;
        rh.crc_ok.then_some(rh)
    }

    /// Reads the fields of a restart header at the reader position for a
    /// stream of these `fbb`, `substream_info` and `flags`, and its CRC: the
    /// header, the bit its CRC stands at and the CRC it should have.
    fn read(
        reader: &mut BitReader<'_>,
        fbb: bool,
        substream_info: u8,
        flags: u16,
        substream: usize,
    ) -> Result<(Self, usize, u8)> {
        let start = reader.position();
        let sync_word = reader.read(14)? as u16;
        match sync_word {
            SYNC_A | SYNC_B | SYNC_C => {}
            other => {
                return Err(Error::malformed(format!(
                    "invalid restart sync word {other:#06X} in substream {substream}"
                )));
            }
        }
        if fbb && sync_word != SYNC_A {
            // FFmpeg's MLP decoder: "MLP must have 0x31ea sync word"
            return Err(Error::malformed(format!(
                "restart sync {sync_word:#06X} in an FBB stream, which restarts on 0x31EA only"
            )));
        }
        if sync_word == SYNC_C && substream != 3 {
            return Err(Error::malformed(format!(
                "restart sync 0x31EC in substream {substream}"
            )));
        }
        if sync_word == SYNC_B && substream == 0 {
            return Err(Error::malformed("restart sync 0x31EB in substream 0"));
        }
        if sync_word == SYNC_A && substream == 1 && substream_info & 8 == 0 && !fbb {
            return Err(Error::malformed(
                "restart sync 0x31EA in substream 1 of a stream that requires 0x31EB",
            ));
        }

        let mut rh = Self {
            sync_word,
            output_timing: reader.read(16)? as u16,
            min_chan: reader.read(4)? as u8,
            max_chan: reader.read(4)? as u8,
            max_matrix_chan: reader.read(4)? as u8,
            dither_shift: reader.read(4)? as u8,
            dither_seed: reader.read(23)?,
            max_shift: reader.read(4)? as u8,
            max_lsbs: reader.read(5)? as u8,
            max_bits: reader.read(5)? as u8,
            max_bits_repeat: reader.read(5)? as u8,
            error_protect: reader.read_bool()?,
            lossless_check: reader.read(8)? as u8,
            hires_output_timing: false,
            reserved_bits: 0,
            heavy_drc_present: false,
            unannounced_heavy_drc_bit: false,
            heavy_drc_gain_update: None,
            heavy_drc_time_update: None,
            heavy_drc_unused: 0,
            ch_assign: [0; MAX_CHANNELS],
            crc: 0,
            crc_ok: false,
        };
        if rh.max_bits != rh.max_bits_repeat {
            return Err(Error::malformed(format!(
                "max_bits {} differs from its repeat {}",
                rh.max_bits, rh.max_bits_repeat
            )));
        }
        if rh.min_chan > rh.max_chan + 1 || rh.max_chan > rh.max_matrix_chan {
            return Err(Error::malformed(format!(
                "channel range {}..={} exceeds max_matrix_chan {}",
                rh.min_chan, rh.max_chan, rh.max_matrix_chan
            )));
        }
        rh.hires_output_timing = reader.read_bool()?;
        rh.reserved_bits = reader.read(2)? as u8;
        if flags & FLAG_HEAVY_DRC != 0 {
            rh.heavy_drc_present = reader.read_bool()?;
        } else {
            rh.unannounced_heavy_drc_bit = reader.read_bool()?;
        }
        if rh.heavy_drc_present {
            rh.heavy_drc_gain_update = Some(reader.read_signed(9)? as i16);
            rh.heavy_drc_time_update = Some(reader.read(3)? as u8);
        } else {
            rh.heavy_drc_unused = reader.read(12)? as u16;
        }
        let mut seen = 0u16;
        for i in 0..=usize::from(rh.max_matrix_chan) {
            let assign = reader.read(6)? as u8;
            if assign > rh.max_matrix_chan {
                return Err(Error::malformed(format!(
                    "ch_assign[{i}] = {assign} exceeds max_matrix_chan {}",
                    rh.max_matrix_chan
                )));
            }
            if seen & (1 << assign) != 0 {
                return Err(Error::malformed(format!(
                    "ch_assign repeats channel {assign}"
                )));
            }
            seen |= 1 << assign;
            rh.ch_assign[i] = assign;
        }
        let len = reader.position() - start;
        rh.crc = reader.read(8)? as u8;
        let computed = CRC8_RESTART.update_bits(0, reader.data(), start, len);
        rh.crc_ok = computed == rh.crc;
        Ok((rh, start + len, computed))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::au::StreamConfig;
    use crate::testutil::{BitWriter, atmos_major_sync};

    /// Writes a restart header with the given sync word and channel range into `w`
    /// (which must be positioned right after the two block flag bits or anywhere
    /// else: the CRC covers the header only).
    pub(crate) fn push_restart_header(
        w: &mut BitWriter,
        sync_word: u16,
        min_chan: u8,
        max_chan: u8,
        max_matrix_chan: u8,
        error_protect: bool,
    ) {
        let channels = [min_chan, max_chan, max_matrix_chan];
        push_restart_header_saying(w, sync_word, channels, error_protect, 0x0123, 0x5A);
    }

    /// The same with its output time and its lossless check word.
    pub(crate) fn push_restart_header_saying(
        w: &mut BitWriter,
        sync_word: u16,
        [min_chan, max_chan, max_matrix_chan]: [u8; 3],
        error_protect: bool,
        output_timing: u16,
        lossless_check: u8,
    ) {
        let start = w.len;
        w.push(14, u64::from(sync_word));
        w.push(16, u64::from(output_timing));
        w.push(4, u64::from(min_chan));
        w.push(4, u64::from(max_chan));
        w.push(4, u64::from(max_matrix_chan));
        w.push(4, 0); // dither_shift
        w.push(23, 0x2A_BCDE); // dither_seed
        w.push(4, 0); // max_shift
        w.push(5, 24); // max_lsbs
        w.push(5, 24); // max_bits
        w.push(5, 24); // repeat
        w.push(1, u64::from(error_protect));
        w.push(8, u64::from(lossless_check));
        w.push(1, 0); // hires_output_timing
        w.push(2, 0);
        w.push(1, 0); // heavy_drc_present
        w.push(12, 0);
        for ch in 0..=max_matrix_chan {
            w.push(6, u64::from(ch));
        }
        let crc = CRC8_RESTART.update_bits(0, &w.bytes, start, w.len - start);
        w.push(8, u64::from(crc));
    }

    pub(crate) fn atmos_state() -> ParserState {
        let ms = crate::sync::MajorSync::parse(&atmos_major_sync()).unwrap();
        ParserState::new(&StreamConfig::from_major_sync(&ms).unwrap())
    }

    #[test]
    fn parses_and_initialises_the_substream_state() {
        let mut w = BitWriter::default();
        w.push(2, 0b11); // block flags, not part of the header
        push_restart_header(&mut w, SYNC_A, 0, 1, 1, true);
        let mut state = atmos_state();
        state.substream[0].block_size = 40;
        let mut r = BitReader::new(&w.bytes);
        r.skip(2).unwrap();
        let rh = RestartHeader::parse(&mut r, &mut state, 0).unwrap();
        assert_eq!(rh.sync_word, SYNC_A);
        assert_eq!(rh.output_timing, 0x0123);
        assert_eq!(rh.dither_seed, 0x2A_BCDE);
        assert!(rh.crc_ok);
        assert_eq!(&rh.ch_assign[..2], &[0, 1]);
        let ss = &state.substream[0];
        assert!(ss.restart_seen);
        assert_eq!(ss.block_size, 8, "a restart header resets the block size");
        assert_eq!(ss.guards, 0xFF);
        assert!(ss.error_protect);
        assert_eq!(ss.lossless_check, 0x5A);
        assert_eq!(r.position(), w.len);
    }

    #[test]
    fn empty_restart_range_keeps_its_matrix_channels() {
        let mut state = atmos_state();
        for max in 0..15 {
            for min in 0..16 {
                let mut w = BitWriter::default();
                push_restart_header(&mut w, SYNC_B, min, max, max, false);
                let result = RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 2);
                if min > max + 1 {
                    assert!(result.is_err(), "{min}..={max}");
                } else {
                    let header = result.unwrap();
                    assert_eq!(header.coded_channels(), max + 1 - min);
                    assert_eq!(state.substream[2].max_matrix_chan, usize::from(max));
                }
            }
        }
    }

    #[test]
    fn empty_restart_range_must_match_the_declared_presentation_width() {
        let mut sync = crate::MajorSync::parse(&atmos_major_sync()).unwrap();
        let mut state = atmos_state();
        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_B, 6, 5, 5, false);

        sync.format_info.eightch_channel_assignment = 0x004F;
        state.set_channel_meaning(&sync);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 2).is_err());

        sync.format_info.eightch_channel_assignment = 0x000F;
        state.set_channel_meaning(&sync);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 2).is_ok());
    }

    /// What a decoder asks of a segment before it decodes the unit (round 8,
    /// K10): the header a parse reads there, read with no state; nothing
    /// where the segment does not open with a block that carries a header,
    /// where the header's CRC does not hold, or where its sync word is not
    /// one of the substream's.
    #[test]
    fn a_peek_reads_what_a_parse_reads_and_nothing_else() {
        let ms = crate::sync::MajorSync::parse(&atmos_major_sync()).unwrap();
        let config = StreamConfig::from_major_sync(&ms).unwrap();
        let mut w = BitWriter::default();
        w.push(2, 0b11); // block_header_exists, restart_header_exists
        push_restart_header(&mut w, SYNC_C, 8, 11, 11, false);
        let peeked = RestartHeader::peek(&w.bytes, &config, 3).expect("a header");
        let mut state = ParserState::new(&config);
        let mut r = BitReader::new(&w.bytes);
        r.skip(2).unwrap();
        assert_eq!(peeked, RestartHeader::parse(&mut r, &mut state, 3).unwrap());
        assert_eq!(peeked.max_matrix_chan, 11);

        for (byte, bit) in [(0, 0x80), (0, 0x40), (3, 0x04)] {
            let mut other = w.bytes.clone();
            other[byte] ^= bit;
            assert_eq!(
                RestartHeader::peek(&other, &config, 3),
                None,
                "byte {byte}, bit {bit:#04X}"
            );
        }
        assert_eq!(
            RestartHeader::peek(&w.bytes, &config, 2),
            None,
            "0x31EC in substream 2"
        );
    }

    #[test]
    fn rejects_bad_crc_and_misplaced_sync_words() {
        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_A, 0, 1, 1, false);
        let mut corrupted = w.bytes.clone();
        corrupted[3] ^= 0x04;
        let mut state = atmos_state();
        assert!(RestartHeader::parse(&mut BitReader::new(&corrupted), &mut state, 0).is_err());

        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_C, 8, 15, 15, false);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 2).is_err());
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 3).is_ok());
        assert_eq!(state.substream[3].max_matrix_chan, 15);

        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_B, 0, 1, 1, false);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 0).is_err());
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 1).is_ok());
    }

    /// An FBB (DVD-Audio) stream restarts on 0x31EA in every substream, the
    /// second one included, whatever `substream_info` says.
    #[test]
    fn an_fbb_stream_restarts_on_0x31ea_only() {
        let ms = crate::sync::MajorSync::parse(&crate::testutil::fbb_major_sync()).unwrap();
        let mut state = ParserState::new(&StreamConfig::from_major_sync(&ms).unwrap());
        assert!(state.fbb);
        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_B, 2, 5, 5, false);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 1).is_err());
        let mut w = BitWriter::default();
        push_restart_header(&mut w, SYNC_A, 2, 5, 5, false);
        assert!(RestartHeader::parse(&mut BitReader::new(&w.bytes), &mut state, 1).is_ok());
    }
}
