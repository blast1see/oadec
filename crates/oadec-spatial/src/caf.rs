//! Core Audio Format writer: the container of the DAMF `.atmos.audio` file
//! (24-bit big-endian linear PCM), and of `decode --format caf`.
//!
//! Layout: `caff` + version 1 + flags 0; a `desc` chunk (sample rate as a
//! big-endian double, `lpcm`, the format flags, bytes per packet, frames per
//! packet 1, channels, bits); for a decode, a `chan` chunk (the channel
//! layout); a `data` chunk whose size is written as −1 while streaming and
//! patched on close, holding a 4-byte edit count and the interleaved samples.
//! Every size is a 64-bit field, so a file past 4 GiB needs nothing of its
//! own, and a file whose size was never patched still reads to its end: −1
//! is the format's "to the end of the file" for a last `data` chunk.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Bytes per sample of the DAMF audio.
pub const BYTES_PER_SAMPLE: u64 = 3;

/// `kCAFLinearPCMFormatFlagIsFloat`.
const FLAG_FLOAT: u32 = 1;
/// `kCAFLinearPCMFormatFlagIsLittleEndian`.
const FLAG_LITTLE_ENDIAN: u32 = 2;
/// `kCAFChannelLayoutTag_UseChannelBitmap`: the bitmap names the channels.
const TAG_BITMAP: u32 = 1 << 16;
/// `kCAFChannelLayoutTag_DiscreteInOrder`, with the channel count in its low
/// 16 bits: channels that name no loudspeaker.
const TAG_DISCRETE_IN_ORDER: u32 = 147 << 16;

/// How the samples of a CAF file are coded, and the layout it declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CafFormat {
    pub rate: u32,
    pub channels: u32,
    /// Bits of a sample.
    pub bits: u32,
    /// IEEE float rather than integer.
    pub float: bool,
    /// Little-endian rather than big-endian.
    pub little_endian: bool,
    /// The `chan` chunk: none (the DAMF audio), or of the `WAVEFORMATEXTENSIBLE`
    /// channel mask, whose bits a CAF channel bitmap has the same: a bitmap
    /// where it is not zero, and channels discrete in order where it is.
    pub layout: Option<u32>,
}

impl CafFormat {
    /// The DAMF audio: 24-bit big-endian integers, no layout chunk.
    #[must_use]
    pub const fn damf(rate: u32, channels: u32) -> Self {
        Self {
            rate,
            channels,
            bits: 24,
            float: false,
            little_endian: false,
            layout: None,
        }
    }

    const fn bytes_per_frame(&self) -> u32 {
        self.channels * self.bits / 8
    }
}

/// The size of a `data` chunk holding `bytes` of samples: the edit count and
/// the samples.
#[must_use]
pub const fn data_chunk_size(bytes: u64) -> i64 {
    4 + bytes as i64
}

/// Streaming CAF writer.
#[derive(Debug)]
pub struct CafWriter {
    out: BufWriter<File>,
    channels: usize,
    bytes_per_frame: u64,
    data_bytes: u64,
    data_size_pos: u64,
    buf: Vec<u8>,
}

impl CafWriter {
    /// Creates the audio file of a DAMF set and writes its header.
    pub fn create(path: &Path, sample_rate: u32, channels: usize) -> io::Result<Self> {
        let file = crate::create_file(path)?;
        Self::start(
            BufWriter::with_capacity(4 << 20, file),
            &CafFormat::damf(sample_rate, channels as u32),
        )
    }

    /// Writes the header of a file of `format` to `out`, a file at its start.
    pub fn start(mut out: BufWriter<File>, format: &CafFormat) -> io::Result<Self> {
        out.write_all(b"caff")?;
        out.write_all(&1u16.to_be_bytes())?;
        out.write_all(&0u16.to_be_bytes())?;
        out.write_all(b"desc")?;
        out.write_all(&32i64.to_be_bytes())?;
        out.write_all(&f64::from(format.rate).to_be_bytes())?;
        out.write_all(b"lpcm")?;
        let flags = if format.float { FLAG_FLOAT } else { 0 }
            | if format.little_endian {
                FLAG_LITTLE_ENDIAN
            } else {
                0
            };
        out.write_all(&flags.to_be_bytes())?;
        out.write_all(&format.bytes_per_frame().to_be_bytes())?;
        out.write_all(&1u32.to_be_bytes())?; // frames per packet
        out.write_all(&format.channels.to_be_bytes())?;
        out.write_all(&format.bits.to_be_bytes())?;
        let mut data_size_pos = 8 + 12 + 32 + 4;
        if let Some(mask) = format.layout {
            let tag = if mask == 0 {
                TAG_DISCRETE_IN_ORDER | (format.channels & 0xFFFF)
            } else {
                TAG_BITMAP
            };
            out.write_all(b"chan")?;
            out.write_all(&12i64.to_be_bytes())?;
            out.write_all(&tag.to_be_bytes())?;
            out.write_all(&mask.to_be_bytes())?;
            out.write_all(&0u32.to_be_bytes())?; // channel descriptions
            data_size_pos += 12 + 12;
        }
        out.write_all(b"data")?;
        out.write_all(&(-1i64).to_be_bytes())?;
        out.write_all(&0u32.to_be_bytes())?; // edit count
        Ok(Self {
            out,
            channels: format.channels as usize,
            bytes_per_frame: u64::from(format.bytes_per_frame().max(1)),
            data_bytes: 0,
            data_size_pos,
            // grown by the first write_samples: a file written with
            // write_bytes, as a decode's is, never needs it
            buf: Vec::new(),
        })
    }

    /// Output channels.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Frames written so far.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.data_bytes / self.bytes_per_frame
    }

    /// Writes interleaved 24-bit samples (`samples.len()` must be a multiple of
    /// the channel count) as big-endian bytes, the DAMF audio's format;
    /// values outside the 24-bit range are clipped.
    pub fn write_samples(&mut self, samples: &[i32]) -> io::Result<()> {
        debug_assert!(samples.len().is_multiple_of(self.channels));
        // three bytes a sample, the high byte first, into a buffer of the
        // size of the samples: every byte of it is written
        self.buf
            .resize(samples.len() * BYTES_PER_SAMPLE as usize, 0);
        for (bytes, &s) in self.buf.as_chunks_mut::<3>().0.iter_mut().zip(samples) {
            let [_, high, middle, low] = crate::clamp_i24(s).0.to_be_bytes();
            *bytes = [high, middle, low];
        }
        self.out.write_all(&self.buf)?;
        self.data_bytes += self.buf.len() as u64;
        Ok(())
    }

    /// Writes samples already coded as the format of the file says, whole
    /// frames of every channel.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.data_bytes += bytes.len() as u64;
        Ok(())
    }

    /// Flushes, patches the data size and closes the file; returns the frames written.
    pub fn finish(mut self) -> io::Result<u64> {
        self.out.flush()?;
        let frames = self.frames();
        let mut file = self
            .out
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        file.seek(SeekFrom::Start(self.data_size_pos))?;
        file.write_all(&data_chunk_size(self.data_bytes).to_be_bytes())?;
        file.flush()?;
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_data_are_laid_out_as_expected() {
        let dir = std::env::temp_dir().join(format!("oadec-caf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.caf");
        let mut w = CafWriter::create(&path, 48000, 2).unwrap();
        w.write_samples(&[1, -1, 0x7F_FFFF, -0x80_0000, 0x100_0000, 5])
            .unwrap();
        assert_eq!(w.finish().unwrap(), 3);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"caff");
        assert_eq!(&bytes[8..12], b"desc");
        assert_eq!(
            f64::from_be_bytes(bytes[20..28].try_into().unwrap()),
            48000.0
        );
        assert_eq!(&bytes[28..32], b"lpcm");
        assert_eq!(u32::from_be_bytes(bytes[36..40].try_into().unwrap()), 6); // bytes per packet
        assert_eq!(u32::from_be_bytes(bytes[44..48].try_into().unwrap()), 2); // channels
        assert_eq!(u32::from_be_bytes(bytes[48..52].try_into().unwrap()), 24);
        assert_eq!(&bytes[52..56], b"data");
        assert_eq!(
            i64::from_be_bytes(bytes[56..64].try_into().unwrap()),
            4 + 18
        );
        let data = &bytes[68..];
        assert_eq!(&data[0..3], &[0x00, 0x00, 0x01]);
        assert_eq!(&data[3..6], &[0xFF, 0xFF, 0xFF]);
        assert_eq!(&data[6..9], &[0x7F, 0xFF, 0xFF]);
        assert_eq!(&data[9..12], &[0x80, 0x00, 0x00]);
        assert_eq!(&data[12..15], &[0x7F, 0xFF, 0xFF], "clipped");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-caf-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("t.caf")
    }

    /// A decode's CAF: little-endian samples as they are given, the format
    /// flags of a float and of an integer, a `chan` chunk with the channel
    /// bitmap, and the data size patched on close.
    #[test]
    fn a_coded_format_writes_its_flags_its_layout_and_the_bytes_given() {
        let path = temp("coded");
        let format = CafFormat {
            rate: 48_000,
            channels: 6,
            bits: 32,
            float: true,
            little_endian: true,
            layout: Some(0x60F),
        };
        let out = BufWriter::new(File::create(&path).unwrap());
        let mut w = CafWriter::start(out, &format).unwrap();
        let bytes: Vec<u8> = (0..48u8).collect();
        w.write_bytes(&bytes).unwrap();
        w.write_bytes(&bytes).unwrap();
        assert_eq!(w.frames(), 4);
        assert_eq!(w.finish().unwrap(), 4);
        let b = std::fs::read(&path).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        let be64 = |at: usize| i64::from_be_bytes(b[at..at + 8].try_into().unwrap());
        assert_eq!(&b[28..32], b"lpcm");
        assert_eq!(be32(32), 1 | 2, "float, little-endian");
        assert_eq!(be32(36), 24, "bytes per packet");
        assert_eq!(be32(44), 6);
        assert_eq!(be32(48), 32);
        assert_eq!(&b[52..56], b"chan");
        assert_eq!(be64(56), 12);
        assert_eq!(be32(64), 1 << 16, "use the channel bitmap");
        assert_eq!(be32(68), 0x60F);
        assert_eq!(be32(72), 0, "no channel descriptions");
        assert_eq!(&b[76..80], b"data");
        assert_eq!(be64(80), 4 + 96);
        assert_eq!(be32(88), 0, "edit count");
        assert_eq!(&b[92..140], &bytes[..]);
        assert_eq!(b.len(), 92 + 96);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A layout without a bitmap says its channels are discrete and in
    /// order; an integer format has no float flag.
    #[test]
    fn a_layout_of_mask_zero_is_discrete_in_order() {
        let path = temp("discrete");
        let format = CafFormat {
            rate: 44_100,
            channels: 10,
            bits: 24,
            float: false,
            little_endian: true,
            layout: Some(0),
        };
        let out = BufWriter::new(File::create(&path).unwrap());
        let w = CafWriter::start(out, &format).unwrap();
        assert_eq!(w.finish().unwrap(), 0);
        let b = std::fs::read(&path).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(f64::from_be_bytes(b[20..28].try_into().unwrap()), 44_100.0);
        assert_eq!(be32(32), 2, "little-endian integer");
        assert_eq!(be32(36), 30);
        assert_eq!(be32(64), (147 << 16) | 10, "discrete in order, 10 channels");
        assert_eq!(be32(68), 0);
        assert_eq!(&b[76..80], b"data");
        assert_eq!(i64::from_be_bytes(b[80..88].try_into().unwrap()), 4);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The data size is a 64-bit field: a size past 4 GiB is written whole
    /// (the arithmetic, without writing the bytes).
    #[test]
    fn the_data_size_is_sixty_four_bits() {
        assert_eq!(data_chunk_size(5 << 30), 4 + (5_i64 << 30));
    }
}
