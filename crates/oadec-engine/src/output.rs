//! Where the samples of a decode go: the container, the sample format, and
//! one file of every channel or one file for each.
//!
//! A decode makes 24-bit integers (TrueHD, MLP) or 32-bit floats (AC-3,
//! E-AC-3, a render) and hands them over packed, as a headerless file holds
//! them ([`PcmSink`]). What is written of them is decided here, by the
//! [`PcmForm`] a [`PcmFile`] is made with: the container (headerless,
//! WAVE, CAF or Wave64), the sample format (`--sample-format`), and a file
//! per channel (`--split-mono`). The decode itself does not change: a form
//! that asks for nothing writes the bytes it is handed, as it always did.
//!
//! A float becomes an integer by one rule: scaled by 2^(bits-1), rounded to
//! the nearest integer with ties to even (the rounding of IEEE 754, and the
//! one a C `lrintf` gives by default), and clipped to the range, so +1.0 is
//! one past the largest integer and is clipped to it while -1.0 is the
//! smallest. Every step is exact in single precision, so the result does
//! not depend on the machine. What is clipped is counted, with the peak, for
//! the run to say ([`Clipping`]). A 24-bit integer becomes a 32-bit one
//! shifted up eight bits and a float divided by 2^23, both exactly.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use oadec_spatial::caf::{CafFormat, CafWriter};
#[cfg(windows)]
use oadec_spatial::staged::dos_device;
use oadec_spatial::staged::{Closed, Settled, Staged, open_to_write, put_on_disk, settle};
pub use oadec_spatial::staged::{Cut, Delivered};

use crate::decode::{PcmSink, WavOut, WavSample, WavSpec};
use crate::integrity::{Reason, Record, WrittenOutput};
use crate::source::MkvTrack;

mod tail;
use tail::Ending;
pub(crate) use tail::LastBytes;
pub use tail::{access_units_end_short, ends_inside_a_unit};

/// The container of a decode to samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// Headerless interleaved little-endian samples.
    Pcm,
    /// WAVE, format extensible; RF64 once it passes 4 GiB.
    Wav,
    /// Core Audio Format, little-endian samples and a channel layout chunk.
    Caf,
    /// Sony Wave64: WAVE's chunks under GUIDs, with 64-bit sizes.
    W64,
}

impl Container {
    /// The name `--format` gives it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pcm => "pcm",
            Self::Wav => "wav",
            Self::Caf => "caf",
            Self::W64 => "w64",
        }
    }

    /// Whether the file has a header that says what its channels are.
    #[must_use]
    pub const fn states_the_channels(self) -> bool {
        !matches!(self, Self::Pcm)
    }
}

/// How the samples of a decode are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmForm {
    pub container: Container,
    /// The sample format written; `None` for the one the decode makes.
    pub sample: Option<WavSample>,
    /// A mono file for each channel, named by its label ([`mono_file`]),
    /// instead of one file of every channel.
    pub split: bool,
    /// A `bext` chunk in each WAVE file ([`crate::decode::bext_chunk`]),
    /// its time reference the first sample of the file
    /// ([`PcmSink::first_sample`]); nothing in the other containers.
    pub bext: bool,
}

impl PcmForm {
    /// One file of `container`, of the samples the decode makes.
    #[must_use]
    pub const fn of(container: Container) -> Self {
        Self {
            container,
            sample: None,
            split: false,
            bext: false,
        }
    }

    /// What is written of samples shaped as `spec`: the sample format asked
    /// for, or theirs.
    #[must_use]
    pub const fn written(&self, spec: WavSpec) -> WavSpec {
        WavSpec {
            sample: match self.sample {
                Some(sample) => sample,
                None => spec.sample,
            },
            ..spec
        }
    }
}

/// The file the channel labelled `label` of a split output named `name` is
/// written to: the label before the extension, or after a name that has none
/// (`film.wav` gives `film.L.wav`; `film` gives `film.L`).
#[must_use]
pub fn mono_file(name: &Path, label: &str) -> PathBuf {
    match (name.file_stem(), name.extension()) {
        (Some(stem), Some(ext)) => {
            let mut file = stem.to_os_string();
            file.push(format!(".{label}."));
            file.push(ext);
            name.with_file_name(file)
        }
        _ => label_after(name, label),
    }
}

/// `name` with `.label` after the whole of it, as [`mono_file`] names the
/// file of a name without an extension.
fn label_after(name: &Path, label: &str) -> PathBuf {
    let mut file = name.as_os_str().to_os_string();
    file.push(format!(".{label}"));
    PathBuf::from(file)
}

/// The labels the files of a split output are named by: the decode's, with
/// what a file name cannot hold made `_`, a channel without one, or with an
/// empty one, called `chN` (counted from 1), and a label met before given
/// its position after a `-` (`L`, then `L-3`), again until it is one no
/// channel has, so that no two files are one. Labels that differ in case
/// alone are met before, since a file system may not tell them apart.
pub(crate) fn file_labels(names: &[String], channels: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(channels);
    for k in 0..channels {
        let mut label: String = names
            .get(k)
            .map(|n| {
                n.chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if label.is_empty() {
            label = format!("ch{}", k + 1);
        }
        while out.iter().any(|o| o.eq_ignore_ascii_case(&label)) {
            label = format!("{label}-{}", k + 1);
        }
        out.push(label);
    }
    out
}

/// The `WAVEFORMATEXTENSIBLE` mask of channel `k` alone, of an output of
/// `channels` whose mask is `mask`: the channel's own speaker bit where the
/// decode gave one for each channel (`masks`, [`PcmSink::channel_names`]),
/// which a mono file can carry although the whole output has none; else the
/// `k`th bit set in `mask`, lowest first, where it names all `channels`; 0
/// where neither does.
pub(crate) fn mono_mask(masks: &[u32], mask: u32, channels: usize, k: usize) -> u32 {
    if masks.len() == channels {
        let own = masks[k];
        return if own.count_ones() == 1 { own } else { 0 };
    }
    if mask.count_ones() as usize != channels {
        return 0;
    }
    let mut bits = mask;
    for _ in 0..k {
        bits &= bits - 1;
    }
    bits.isolate_lowest_one()
}

/// What a decode split into a file of each channel warns of: the channels,
/// `names` in the order written, whose speaker bit in `masks`
/// ([`PcmSink::channel_names`]) is none, so that their files carry an
/// unassigned mask (`mono_mask`), in the words of a render's note; `None`
/// where every file carries its bit. The mask of the whole output, and the
/// order it is written in, say nothing of the files.
#[must_use]
pub fn split_mask_warning(names: &[String], masks: &[u32]) -> Option<String> {
    let unnamed: Vec<&str> = names
        .iter()
        .zip(masks)
        .filter(|&(_, mask)| mask.count_ones() != 1)
        .map(|(name, _)| name.as_str())
        .collect();
    (!unnamed.is_empty()).then(|| {
        format!(
            "WAVE has no channel mask bit for {}; writing an unassigned mask in their files",
            unnamed.join(", ")
        )
    })
}

/// A float in [-1, 1) as a `bits`-bit integer, by the rule of the module:
/// scaled, rounded with ties to even, clipped. The flag says it was clipped.
/// A NaN, which no decode makes, is 0.
#[must_use]
pub(crate) fn float_to_int(v: f32, bits: u32) -> (i32, bool) {
    let scale = (1u64 << (bits - 1)) as f32;
    let x = (v * scale).round_ties_even();
    if x >= scale {
        (((1u64 << (bits - 1)) - 1) as i32, true)
    } else if x < -scale {
        ((-(1i64 << (bits - 1))) as i32, true)
    } else {
        (x as i32, false)
    }
}

/// What a conversion from floats to integers had to clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clipping {
    /// Samples outside the range of the integers, written at its nearer end.
    pub samples: u64,
    /// The largest magnitude of a sample converted; full scale is 1.
    pub peak: f32,
    /// Bits of the integers.
    pub bits: u32,
}

/// The largest float a conversion to `bits`-bit integers does not clip: the
/// float below 1.0 that [`float_to_int`] keeps. For 24 bits it is
/// 1 - 2^-23, since the float above it, 1 - 2^-24, rounds up to 2^23; for 32
/// bits it is 1 - 2^-24, the largest float below 1.0, since 1 - 2^-31 is no
/// float.
fn largest_kept(bits: u32) -> f32 {
    let mut top = 1.0_f32;
    while float_to_int(top, bits).1 {
        top = f32::from_bits(top.to_bits() - 1);
    }
    top
}

impl Clipping {
    /// The peak in dB relative to full scale; `None` where the peak is 0,
    /// as it is of silence.
    #[must_use]
    pub fn peak_dbfs(&self) -> Option<f64> {
        (self.peak > 0.0).then(|| 20.0 * f64::from(self.peak).log10())
    }

    /// The gain in dB, in hundredths rounded down, that would have kept
    /// every sample inside the range, applied to the floats before their
    /// conversion as a 32-bit factor or in double precision: one that brings
    /// the peak to the largest float kept (`largest_kept`), and a hundredth
    /// lower where the rounding of the factor or of the product would still
    /// land past it. `None` where nothing was clipped.
    #[must_use]
    pub fn gain_db(&self) -> Option<f64> {
        if self.samples == 0 || !self.peak.is_finite() {
            return None;
        }
        let top = f64::from(largest_kept(self.bits));
        let mut hundredths = (100.0 * 20.0 * (top / f64::from(self.peak)).log10()).floor() as i64;
        while self.clips_at(hundredths) {
            hundredths -= 1;
        }
        Some(hundredths as f64 / 100.0)
    }

    /// Whether the peak still clips with a gain of `hundredths` of a dB,
    /// applied as a 32-bit factor or in double precision.
    fn clips_at(&self, hundredths: i64) -> bool {
        let gain = 10f64.powf(hundredths as f64 / 100.0 / 20.0);
        float_to_int(self.peak * gain as f32, self.bits).1
            || float_to_int((f64::from(self.peak) * gain) as f32, self.bits).1
    }

    /// What a report says of it.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "samples": self.samples,
            "peak_dbfs": self.peak_dbfs(),
            "gain_db": self.gain_db(),
        })
    }

    /// What a run says of it, on stderr; nothing where nothing was clipped.
    #[must_use]
    pub fn said(&self) -> Option<String> {
        let gain = self.gain_db()?;
        let peak = self.peak_dbfs()?;
        Some(format!(
            "warning: {} sample{} clipped to {}-bit integers (peak {peak:+.2} dBFS); \
             a gain of {gain:.2} dB or lower would avoid it, and --sample-format f32 keeps them",
            self.samples,
            if self.samples == 1 { "" } else { "s" },
            self.bits,
        ))
    }
}

/// Samples of one format turned into another, as they go by.
#[derive(Debug, Clone, Copy)]
pub struct Converter {
    from: WavSample,
    to: WavSample,
    clipped: u64,
    peak: f32,
}

/// A 24-bit little-endian sample, sign-extended.
fn s24(b: &[u8]) -> i32 {
    i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8
}

fn f32le(b: &[u8]) -> f32 {
    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn s32le(b: &[u8]) -> i32 {
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn put_s24(out: &mut Vec<u8>, v: i32) {
    let [low, middle, high, _] = v.to_le_bytes();
    out.extend_from_slice(&[low, middle, high]);
}

impl Converter {
    /// A conversion of samples of `from` to `to`; `None` where the two are
    /// one.
    #[must_use]
    pub fn new(from: WavSample, to: WavSample) -> Option<Self> {
        (from != to).then_some(Self {
            from,
            to,
            clipped: 0,
            peak: 0.0,
        })
    }

    /// Appends `input`, samples of the format converted from, to `out` as
    /// samples of the format converted to.
    pub fn convert(&mut self, input: &[u8], out: &mut Vec<u8>) {
        use WavSample::{Float32, Int24, Int32};
        let n = input.len() / self.from.bytes();
        out.reserve(n * self.to.bytes());
        match (self.from, self.to) {
            (Int24, Int32) => {
                for b in input.as_chunks::<3>().0 {
                    out.extend_from_slice(&(s24(b) << 8).to_le_bytes());
                }
            }
            (Int24, Float32) => {
                for b in input.as_chunks::<3>().0 {
                    out.extend_from_slice(&(s24(b) as f32 / 8_388_608.0).to_le_bytes());
                }
            }
            (Float32, Int24 | Int32) => {
                let bits = if self.to == Int24 { 24 } else { 32 };
                for b in input.as_chunks::<4>().0 {
                    let v = f32le(b);
                    self.peak = self.peak.max(v.abs());
                    let (i, clipped) = float_to_int(v, bits);
                    self.clipped += u64::from(clipped);
                    if bits == 24 {
                        put_s24(out, i);
                    } else {
                        out.extend_from_slice(&i.to_le_bytes());
                    }
                }
            }
            // no decode makes 32-bit integers; taken as the integers they
            // are, rounded to 24 bits, the top 128 held at the largest. The
            // clips counted are of floats ([`Self::clipping`]), so these
            // are not.
            (Int32, Int24) => {
                for b in input.as_chunks::<4>().0 {
                    let (v, _) = oadec_spatial::clamp_i24(
                        (f64::from(s32le(b)) / 256.0).round_ties_even() as i32,
                    );
                    put_s24(out, v);
                }
            }
            (Int32, Float32) => {
                for b in input.as_chunks::<4>().0 {
                    let v = (f64::from(s32le(b)) / 2_147_483_648.0) as f32;
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            (Int24, Int24) | (Float32, Float32) | (Int32, Int32) => out.extend_from_slice(input),
        }
    }

    /// What the conversion clipped, where it turns floats into integers.
    #[must_use]
    pub fn clipping(&self) -> Option<Clipping> {
        (self.from.is_float() && !self.to.is_float()).then_some(Clipping {
            samples: self.clipped,
            peak: self.peak,
            bits: if self.to == WavSample::Int24 { 24 } else { 32 },
        })
    }
}

/// `riff`, the GUID a Wave64 file begins with.
const W64_RIFF: [u8; 16] = [
    b'r', b'i', b'f', b'f', 0x2E, 0x91, 0xCF, 0x11, 0xA5, 0xD6, 0x28, 0xDB, 0x04, 0xC1, 0x00, 0x00,
];
/// The GUIDs of Wave64's `wave` form and its `fmt ` and `data` chunks: the
/// FourCC, then the same twelve bytes.
const W64_TAIL: [u8; 12] = [
    0xF3, 0xAC, 0xD3, 0x11, 0x8C, 0xD1, 0x00, 0xC0, 0x4F, 0x8E, 0xDB, 0x8A,
];

fn w64_guid(fourcc: &[u8; 4]) -> [u8; 16] {
    let mut g = [0; 16];
    g[..4].copy_from_slice(fourcc);
    g[4..].copy_from_slice(&W64_TAIL);
    g
}

/// Bytes of the header of a Wave64 file of integers: the `riff` header with
/// its size and `wave`, the `fmt ` chunk with an extensible format, and the
/// header of the `data` chunk. A chunk's size counts its 24-byte header.
pub(crate) const W64_HEADER_LEN: u64 = 16 + 8 + 16 + 24 + 40 + 24;

/// Bytes of the `fact` chunk of a Wave64 file of floats, between `fmt ` and
/// `data`: its GUID, its size (which counts them) and the samples of each
/// channel as 64 bits.
pub(crate) const W64_FACT_LEN: u64 = 16 + 8 + 8;

/// A Wave64 file being written: the header first with its sizes unknown,
/// the samples, and the sizes when it is closed (or dropped, as a WAVE file
/// is), every one of them 64 bits wide. A file of floats has a `fact`
/// chunk, its count of samples written with the sizes.
#[derive(Debug)]
pub(crate) struct W64Out {
    out: BufWriter<File>,
    spec: WavSpec,
    /// Bytes before the samples: the header, `data`'s size its last eight.
    header_len: u64,
    /// Where the count of the `fact` chunk is, in a file of floats.
    fact_at: Option<u64>,
    data_len: u64,
    closed: bool,
}

impl W64Out {
    pub(crate) fn create(mut out: BufWriter<File>, spec: WavSpec) -> io::Result<Self> {
        let mut header = Vec::with_capacity((W64_HEADER_LEN + W64_FACT_LEN) as usize);
        header.extend_from_slice(&W64_RIFF);
        header.extend_from_slice(&0u64.to_le_bytes());
        header.extend_from_slice(&w64_guid(b"wave"));
        header.extend_from_slice(&w64_guid(b"fmt "));
        header.extend_from_slice(&(24u64 + 40).to_le_bytes());
        header.extend_from_slice(&crate::decode::wave_fmt_body(spec));
        let mut fact_at = None;
        if spec.sample.is_float() {
            header.extend_from_slice(&w64_guid(b"fact"));
            header.extend_from_slice(&W64_FACT_LEN.to_le_bytes());
            fact_at = Some(header.len() as u64);
            header.extend_from_slice(&0u64.to_le_bytes());
        }
        header.extend_from_slice(&w64_guid(b"data"));
        header.extend_from_slice(&24u64.to_le_bytes());
        out.write_all(&header)?;
        Ok(Self {
            out,
            spec,
            header_len: header.len() as u64,
            fact_at,
            data_len: 0,
            closed: false,
        })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.data_len += bytes.len() as u64;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.close()
    }

    fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        // the chunks are aligned to eight bytes; the pad is outside the size
        let pad = (8 - self.data_len % 8) % 8;
        self.out.write_all(&[0u8; 7][..pad as usize])?;
        self.out.flush()?;
        let file = self.out.get_mut();
        file.seek(SeekFrom::Start(16))?;
        file.write_all(&(self.header_len + self.data_len + pad).to_le_bytes())?;
        file.seek(SeekFrom::Start(self.header_len - 8))?;
        file.write_all(&(24 + self.data_len).to_le_bytes())?;
        if let Some(at) = self.fact_at {
            let frames = self.data_len / u64::from(self.spec.block_align().max(1));
            file.seek(SeekFrom::Start(at))?;
            file.write_all(&frames.to_le_bytes())?;
        }
        file.flush()
    }
}

impl Drop for W64Out {
    fn drop(&mut self) {
        if !self.closed {
            // nothing to report an error to; the decode is already failing
            let _ = self.close();
        }
    }
}

/// A CAF file of a decode being written, closed when dropped.
#[derive(Debug)]
struct CafOut(Option<CafWriter>);

impl CafOut {
    fn create(out: BufWriter<File>, spec: WavSpec) -> io::Result<Self> {
        let format = CafFormat {
            rate: spec.rate,
            channels: u32::from(spec.channels),
            bits: spec.sample.bytes() as u32 * 8,
            float: spec.sample.is_float(),
            little_endian: true,
            layout: Some(spec.mask),
        };
        Ok(Self(Some(CafWriter::start(out, &format)?)))
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0
            .as_mut()
            .expect("open until finished")
            .write_bytes(bytes)
    }

    fn finish(mut self) -> io::Result<()> {
        self.0.take().map_or(Ok(()), |w| w.finish().map(|_| ()))
    }
}

impl Drop for CafOut {
    fn drop(&mut self) {
        if let Some(w) = self.0.take() {
            let _ = w.finish();
        }
    }
}

/// One file being written.
#[derive(Debug)]
enum Output {
    /// Headerless samples, or a file whose header waits for the first frame.
    Raw(BufWriter<File>),
    Wav(WavOut),
    Caf(CafOut),
    W64(W64Out),
}

impl Output {
    /// The file with the header of `container` for samples shaped as
    /// `spec`, a WAVE file with a `bext` chunk of the time reference `bext`
    /// where there is one.
    fn begin(
        raw: BufWriter<File>,
        container: Container,
        spec: WavSpec,
        bext: Option<u64>,
    ) -> io::Result<Self> {
        Ok(match container {
            Container::Pcm => Self::Raw(raw),
            Container::Wav => Self::Wav(WavOut::create_with(raw, spec, bext)?),
            Container::Caf => Self::Caf(CafOut::create(raw, spec)?),
            Container::W64 => Self::W64(W64Out::create(raw, spec)?),
        })
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Raw(w) => w.write_all(bytes),
            Self::Wav(w) => w.write(bytes),
            Self::Caf(w) => w.write(bytes),
            Self::W64(w) => w.write(bytes),
        }
    }

    /// Closes the file; says whether a WAVE file became RF64.
    fn finish(self) -> io::Result<bool> {
        match self {
            Self::Raw(mut w) => w.flush().map(|()| false),
            Self::Wav(w) => w.finish(),
            Self::Caf(w) => w.finish().map(|()| false),
            Self::W64(w) => w.finish().map(|()| false),
        }
    }
}

/// In the tests, a file of an output whose file name holds this (not a
/// directory above it) is opened for reading once it is made, so that
/// writing it fails as a full disk makes it fail: the failure is the
/// system's, at the write it comes at. [`Staged::create`] does it, where the
/// feature `fails-to-write`, test only, puts it in the build.
#[cfg(test)]
pub(crate) const FAILS_TO_WRITE: &str = "fails-to-write";

/// In the tests, a file of an output whose file name holds this is written as
/// any other and cannot be put on the disk, where it is asked to be.
#[cfg(test)]
pub(crate) const FAILS_TO_SYNC: &str = "fails-to-sync";

/// Duplicates a standard stream only when it is a redirected regular file.
///
/// # Errors
/// If an open stream cannot be inspected or duplicated.
pub fn regular_handle(
    #[cfg(unix)] stream: &impl std::os::fd::AsFd,
    #[cfg(windows)] stream: &impl std::os::windows::io::AsHandle,
    #[cfg(not(any(unix, windows)))] _stream: &impl Sized,
) -> io::Result<Option<File>> {
    #[cfg(unix)]
    let owned = stream.as_fd().try_clone_to_owned();
    #[cfg(windows)]
    let owned = stream.as_handle().try_clone_to_owned();
    #[cfg(any(unix, windows))]
    {
        // A closed standard channel is not a redirected regular file.
        #[cfg(unix)]
        const CLOSED: i32 = 9;
        #[cfg(windows)]
        const CLOSED: i32 = 6;
        let owned = match owned {
            Ok(owned) => owned,
            Err(error) if error.raw_os_error() == Some(CLOSED) => return Ok(None),
            Err(error) => return Err(error),
        };
        let file = File::from(owned);
        Ok(is_regular(&file)?.then_some(file))
    }
    #[cfg(not(any(unix, windows)))]
    Ok(None)
}

/// Whether a handle refers to an ordinary file rather than a stream device.
///
/// # Errors
/// If the handle cannot be inspected.
pub fn is_regular(file: &File) -> io::Result<bool> {
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) if special_file(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // Windows supplies synthetic file information for a pipe.
        // It has no timestamps and rejects a file lock as unsupported.
        if metadata.creation_time() == 0 {
            match file.try_lock() {
                Ok(()) => file.unlock()?,
                Err(std::fs::TryLockError::Error(error)) if special_file(&error) => {
                    return Ok(false);
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(metadata.is_file())
}

fn special_file(error: &io::Error) -> bool {
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(1 | 6 | 50 | 109 | 232 | 233)) {
        return true;
    }
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::BrokenPipe
    )
}

/// Guards a file input when opening the files a decode writes. Pipes and
/// streams supplied in memory use the default, empty guard. Of two guards put
/// together ([`OutputGuard::and`]) both files are guarded. On Windows a data
/// stream of the input is the input, and so is the file of an input that is a
/// data stream.
#[derive(Clone, Debug, Default)]
pub struct OutputGuard {
    #[cfg(unix)]
    identity: Vec<(u64, u64)>,
    #[cfg(windows)]
    input: Vec<std::sync::Arc<File>>,
    /// Where the end of the input is looked at once it has been read.
    ending: Ending,
    /// Where the outputs of the input say what they came to.
    record: Record,
}

impl OutputGuard {
    /// The record the outputs of the input are written to as they are closed.
    #[must_use]
    pub const fn record(&self) -> &Record {
        &self.record
    }

    /// The guard of an input whose outputs are written to `record`.
    #[must_use]
    pub fn recorded(mut self, record: &Record) -> Self {
        self.record = record.clone();
        self
    }

    /// This guard, which keeps the file of `other` as well: where a name has
    /// come to lead to another file than the one that was read. The record and
    /// the end of the input stay those of this one.
    #[must_use]
    pub fn and(mut self, other: Self) -> Self {
        #[cfg(unix)]
        self.identity.extend(other.identity);
        #[cfg(windows)]
        self.input.extend(other.input);
        #[cfg(not(any(unix, windows)))]
        drop(other);
        self
    }

    /// Whether the input, once it was read, ended inside a unit: no output of
    /// it is the whole programme.
    #[must_use]
    pub fn input_is_cut(&self) -> bool {
        self.ending.is_inside_a_unit()
    }

    /// `reader`, which reads the input of this guard. The last bytes of an
    /// input that cannot be read again, a pipe, are kept as they are read,
    /// so that an output of it is partial where that of a file is.
    pub fn follow(&mut self, reader: Box<dyn io::Read + Send>) -> Box<dyn io::Read + Send> {
        self.ending.follow(reader)
    }

    /// The guard of an input that is a Matroska file, of which `track` is
    /// read: whether it is cut is asked of the track, and what is protected
    /// stays the file.
    #[must_use]
    pub fn of_track(mut self, track: &MkvTrack) -> Self {
        self.ending = Ending::Track(track.clone());
        self
    }

    /// The guard of an input whose last bytes are kept in `last` as they are
    /// read.
    pub(crate) fn ending_as_read(&self, last: &LastBytes) -> Self {
        let mut guard = self.clone();
        if let Ending::Unknown = guard.ending {
            guard.ending = Ending::Read(last.clone());
        }
        guard
    }

    /// The guard of an input in memory, which `read` gives in order.
    pub(crate) fn ending_in(&self, read: impl FnOnce(&LastBytes)) -> Self {
        let last = LastBytes::default();
        read(&last);
        self.ending_as_read(&last)
    }

    /// Protects the regular file redirected to standard input, if any.
    ///
    /// # Errors
    /// If the standard input handle cannot be inspected.
    pub fn for_stdin() -> io::Result<Self> {
        regular_handle(&io::stdin())?
            .map_or_else(|| Ok(Self::default()), |file| Self::for_open_input(&file))
    }

    /// Rejects two names that refer to the same regular file or would create
    /// the same new file. Windows data streams reserve their base file.
    ///
    /// # Errors
    /// If the paths alias or cannot safely be resolved.
    pub fn check_distinct(path: &Path, other: &Path) -> io::Result<()> {
        let a = base_file(path);
        let b = base_file(other);
        let same = match (a.metadata(), b.metadata()) {
            (Ok(first), Ok(second)) if first.is_file() && second.is_file() => {
                same_existing_file(&a, &b, &first, &second)?
            }
            _ => match (location(&a)?, location(&b)?) {
                (Some(a), Some(b)) => same_name(&a, &b),
                _ => false,
            },
        };
        if same {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} shares a destination with {}",
                    path.display(),
                    other.display()
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn for_input(path: &Path) -> io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() {
            return Ok(Self::default());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self {
                identity: vec![(metadata.dev(), metadata.ino())],
                ending: Ending::of(std::sync::Arc::new(File::open(path)?)),
                record: Record::default(),
            })
        }
        #[cfg(windows)]
        {
            let input = std::sync::Arc::new(File::open(path)?);
            let mut held = vec![input.clone()];
            // the handle of a data stream holds none of the rest of its file
            if let Some(file) = file_of_stream(path)
                && file.is_file()
            {
                held.push(std::sync::Arc::new(File::open(file)?));
            }
            Ok(Self {
                input: held,
                ending: Ending::of(input),
                record: Record::default(),
            })
        }
        #[cfg(not(any(unix, windows)))]
        Ok(Self::default())
    }

    /// Protects an input opened for reading, using the same file the reader
    /// has open. On Windows the duplicate keeps its normal share mode.
    ///
    /// # Errors
    /// When the input cannot be inspected or its handle cannot be duplicated.
    pub fn for_open_input(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(Self::default());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self {
                identity: vec![(metadata.dev(), metadata.ino())],
                ending: Ending::of(std::sync::Arc::new(file.try_clone()?)),
                record: Record::default(),
            })
        }
        #[cfg(windows)]
        {
            let input = std::sync::Arc::new(file.try_clone()?);
            Ok(Self {
                input: vec![input.clone()],
                ending: Ending::of(input),
                record: Record::default(),
            })
        }
        #[cfg(not(any(unix, windows)))]
        Ok(Self::default())
    }

    /// Refuses a data stream of the input: on Windows each stream of a file
    /// is shared on its own, so the file is asked for by its base name.
    fn check_stream(&self, path: &Path) -> io::Result<()> {
        #[cfg(windows)]
        if let Some(file) = file_of_stream(path)
            && let Ok(metadata) = file.metadata()
        {
            self.check_regular(&file, &metadata)?;
        }
        #[cfg(not(windows))]
        let _ = (self, path);
        Ok(())
    }

    /// Checks metadata from an already opened regular destination.
    fn check_regular(&self, path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(unix)]
        if self.identity.contains(&(metadata.dev(), metadata.ino())) {
            return Err(Self::input_alias(path));
        }
        #[cfg(windows)]
        for input in &self.input {
            use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
            // Hard links share a creation time. When the times match, an
            // open that denies read sharing collides with our input reader.
            // A different file with the same time and an active reader
            // can also be refused.
            const SHARE_WRITE_AND_DELETE: u32 = 0x2 | 0x4;
            const SHARING_VIOLATION: i32 = 32;
            let collides = |access: &mut std::fs::OpenOptions| {
                access
                    .share_mode(SHARE_WRITE_AND_DELETE)
                    .open(path)
                    .is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION))
            };
            // a file that is read-only is closed to writing before it is
            // looked at who has it open
            if metadata.creation_time() == input.metadata()?.creation_time()
                && (collides(File::options().write(true)) || collides(File::options().read(true)))
            {
                return Err(Self::input_alias(path));
            }
        }
        #[cfg(not(any(unix, windows)))]
        let _ = (path, metadata);
        Ok(())
    }

    #[cfg(any(unix, windows))]
    fn input_alias(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is the input file", path.display()),
        )
    }

    fn check_writable(&self, path: &Path) -> io::Result<()> {
        self.check_regular(path, &open_to_write(path)?)
    }

    /// Checks an existing target before opening any of a group of files.
    /// Special files are opened only when the writer is ready to use them.
    ///
    /// # Errors
    /// On an alias of the input file or an existing file that is closed to
    /// writing on Windows. One that another program holds is no error here.
    pub fn check(&self, path: &Path) -> io::Result<()> {
        self.check_stream(path)?;
        #[cfg(unix)]
        if !self.identity.is_empty()
            && let Ok(metadata) = path.metadata()
        {
            self.check_regular(path, &metadata)?;
        }
        #[cfg(windows)]
        if !self.input.is_empty() && path.metadata().is_ok_and(|m| m.is_file()) {
            self.check_writable(path).map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidInput {
                    e
                } else {
                    io::Error::new(e.kind(), format!("creating {}: {e}", path.display()))
                }
            })?;
        }
        #[cfg(not(any(unix, windows)))]
        let _ = path;
        Ok(())
    }

    /// Checks a path against an open input or output handle. The target only
    /// needs to be readable. On Windows either kind of existing access can
    /// identify an alias, including a standard output opened for writing.
    ///
    /// # Errors
    /// An alias, or a target whose identity cannot be checked.
    pub fn check_open_target(&self, path: &Path) -> io::Result<()> {
        let path = base_file(path);
        #[cfg(unix)]
        if !self.identity.is_empty()
            && let Ok(metadata) = path.metadata()
            && metadata.is_file()
        {
            self.check_regular(&path, &metadata)?;
        }
        #[cfg(windows)]
        if !self.input.is_empty()
            && let Ok(metadata) = path.metadata()
            && metadata.is_file()
        {
            use std::os::windows::fs::MetadataExt as _;
            for input in &self.input {
                if metadata.creation_time() == input.metadata()?.creation_time()
                    && Self::same_open_file(input, &File::open(base_file(&path.canonicalize()?))?)?
                {
                    return Err(Self::input_alias(&path));
                }
            }
        }
        #[cfg(not(any(unix, windows)))]
        let _ = path;
        Ok(())
    }

    /// Whether two open regular file handles identify the same file.
    ///
    /// # Errors
    /// If a handle cannot be inspected or a Windows file already has an
    /// incompatible lock. The probe releases its locks before returning.
    pub fn same_open_file(first: &File, second: &File) -> io::Result<bool> {
        let (a, b) = (first.metadata()?, second.metadata()?);
        if !a.is_file() || !b.is_file() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            if a.creation_time() != b.creation_time() {
                return Ok(false);
            }
            second.try_lock().map_err(io::Error::from)?;
            second.unlock()?;
            first.try_lock().map_err(io::Error::from)?;
            let same = match second.try_lock() {
                Ok(()) => second.unlock().map(|()| false),
                Err(std::fs::TryLockError::WouldBlock) => Ok(true),
                Err(e) => Err(e.into()),
            };
            first.unlock()?;
            same
        }
        #[cfg(not(any(unix, windows)))]
        Ok(false)
    }

    /// Creates or truncates an accepted output, preserving the input even
    /// where its name can also reach the output.
    ///
    /// # Errors
    /// When the output cannot be opened or would overwrite the input.
    pub fn create(&self, path: &Path) -> io::Result<File> {
        #[cfg(unix)]
        let guarded = !self.identity.is_empty();
        #[cfg(windows)]
        let guarded = !self.input.is_empty();
        #[cfg(not(any(unix, windows)))]
        let guarded = false;
        if guarded {
            self.check_stream(path)?;
            let file = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            // Devices can have no file metadata. Truncate only regular files,
            // using the same handle that was opened without truncation.
            #[cfg(unix)]
            let metadata = Some(file.metadata()?);
            #[cfg(not(unix))]
            let metadata = file.metadata().ok();
            if let Some(metadata) = metadata
                && metadata.is_file()
            {
                self.check_regular(path, &metadata)?;
                file.set_len(0)?;
            }
            return Ok(file);
        }
        File::create(path)
    }

    /// Makes the file to write for an accepted output, beside its name
    /// ([`Staged`]): the file that is there stays as it is.
    ///
    /// # Errors
    /// When the output cannot be made, when the file at its name is closed
    /// to writing, or when it is the input.
    fn stage(&self, path: &Path) -> io::Result<(Staged, File)> {
        self.check_stream(path)?;
        Staged::create_checked(path, |at, there| self.check_regular(at, there))
    }

    /// Why an output of the input, whose closed files are `files`, is not the
    /// whole of it: `cut`, where the decode knows, or that the input ends
    /// inside a unit.
    pub(crate) fn cut(&self, cut: Option<Cut>, files: &[Closed]) -> Option<Cut> {
        let moved = files.iter().any(|file| !file.is_direct());
        cut.or_else(|| (moved && self.ending.is_inside_a_unit()).then_some(Cut::Input))
    }

    /// Ends an output of the input ([`settle`]): no file of it is kept under
    /// the name of the input.
    #[must_use]
    pub fn settle(&self, files: Vec<Closed>, cut: Option<Cut>) -> Settled {
        settle(files, cut, |name| self.check(name).is_err())
    }

    /// [`OutputGuard::check_new_file`] of a report that is written in place,
    /// which no other program may hold.
    ///
    /// # Errors
    /// Those of [`OutputGuard::check_new_file`], and that of opening it.
    pub fn check_sidecar(&self, path: &Path) -> io::Result<()> {
        self.check_new_file(path)?;
        if path.metadata().is_ok_and(|m| m.is_file()) {
            File::options().write(true).open(path)?;
        }
        Ok(())
    }

    /// Checks a late-written report without creating it or truncating a
    /// previous report. A device or pipe is only opened for the actual write.
    ///
    /// # Errors
    /// On an input alias, an existing file closed to writing, or a missing or
    /// invalid parent directory.
    pub fn check_new_file(&self, path: &Path) -> io::Result<()> {
        self.check_stream(path)?;
        match path.metadata() {
            Ok(m) if m.is_file() || m.is_dir() => self.check_writable(path)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                if !parent.metadata()?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "report parent is not a directory",
                    ));
                }
            }
            // A device can refuse the metadata query (for example NUL or
            // CON). The actual open will report any write error.
            _ => {}
        }
        Ok(())
    }
}

/// The name whose identity is shared by every data stream on a Windows file.
#[must_use]
pub fn base_file(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        if let Some(name) = path.file_name() {
            let wide: Vec<_> = name.encode_wide().collect();
            if let Some(colon) = wide.iter().position(|&ch| ch == u16::from(b':')) {
                let base = std::ffi::OsString::from_wide(&wide[..colon]);
                // Windows takes dots and spaces off the end of a name, and
                // these are not at its end: only a resolved path keeps them
                let ends = b". ".map(u16::from);
                if wide[..colon].last().is_some_and(|ch| ends.contains(ch))
                    && let Some(folder) = path.parent()
                    && let Ok(folder) = resolved_path(if folder.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        folder
                    })
                {
                    return folder.join(base).into();
                }
                return path.with_file_name(base).into();
            }
        }
    }
    path.into()
}

/// The file of the data stream `path` names, or leads to by a link; `None`
/// where it names no stream.
#[cfg(windows)]
fn file_of_stream(path: &Path) -> Option<PathBuf> {
    let linked = path.symlink_metadata().is_ok_and(|m| m.is_symlink());
    let led = linked.then(|| path.canonicalize().ok()).flatten();
    match base_file(led.as_deref().unwrap_or(path)) {
        std::borrow::Cow::Owned(file) => Some(file),
        std::borrow::Cow::Borrowed(_) => None,
    }
}

fn same_name(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn same_existing_file(
    a: &Path,
    b: &Path,
    first: &std::fs::Metadata,
    second: &std::fs::Metadata,
) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let _ = (a, b);
        use std::os::unix::fs::MetadataExt as _;
        Ok((first.dev(), first.ino()) == (second.dev(), second.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if first.creation_time() != second.creation_time() {
            return Ok(false);
        }
        if a == b || a.canonicalize()? == b.canonicalize()? {
            return Ok(true);
        }
        // The files of a set can be made in one moment. One that another
        // program holds for itself alone cannot be opened: where the other
        // name is open meanwhile, it leads to another file. Where neither can
        // be opened, both can lead to the one file that is held.
        let held = |e: &io::Error| matches!(e.raw_os_error(), Some(32 | 33));
        let (open, other) = match File::open(a) {
            Err(e) if held(&e) => (b, a),
            _ => (a, b),
        };
        File::open(open)
            .and_then(|open| match File::open(other) {
                Ok(other) => OutputGuard::same_open_file(&open, &other),
                Err(e) if held(&e) => Ok(false),
                Err(e) => Err(e),
            })
            .map_err(|e| {
                let (a, b) = (a.display(), b.display());
                io::Error::new(e.kind(), format!("{a} cannot be told from {b}: {e}"))
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (first, second);
        Ok(a.canonicalize()? == b.canonicalize()?)
    }
}

/// A regular file location, including a name that has yet to be created.
/// Existing special files have no location to protect.
///
/// # Errors
/// If a path cannot be resolved, for example if it is a dangling symlink.
pub fn location(path: &Path) -> io::Result<Option<PathBuf>> {
    let base = base_file(path);
    let path = base.as_ref();
    if path.metadata().is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        return Ok(None);
    }
    #[cfg(windows)]
    if dos_device(path) && path.canonicalize().is_err() {
        return Ok(None);
    }
    resolved_path(path).map(Some)
}

fn resolved_path(path: &Path) -> io::Result<PathBuf> {
    if let Ok(resolved) = path.canonicalize() {
        return Ok(resolved);
    }
    // A dangling link can become the same destination once the log is made.
    // Refuse it while the link is still safe to leave untouched.
    if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return Err(io::Error::other("unresolved destination symlink"));
    }
    let absolute = std::path::absolute(path)?;
    let Some(name) = absolute.file_name() else {
        return Ok(absolute);
    };
    let parent = absolute.parent().unwrap_or(Path::new("."));
    if parent == absolute {
        return Ok(absolute);
    }
    // Resolve the first existing ancestor for an output directory a writer
    // may create later.
    Ok(resolved_path(parent)?.join(name))
}

/// `e`, what a write to `path`, or its closing, failed with, with the file
/// named, as the failure to make it names it (docs/output.md): the system's
/// reason alone names none, and an output of several files leaves the
/// reader to guess which one, and on which disk. The kind is kept.
fn writing(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("writing {}: {e}", path.display()))
}

/// The line of an output whose files, `delivered`, are kept beside the names
/// asked for.
pub(crate) fn partial_said(delivered: &[Delivered]) -> Option<String> {
    let why = delivered.iter().find_map(|file| file.partial)?;
    let names: Vec<String> = delivered
        .iter()
        .map(|file| file.path.display().to_string())
        .collect();
    Some(format!(
        "warning: the output is partial ({}): {}",
        why.words(),
        names.join(" ")
    ))
}

/// One file written beside its name and moved onto it once it is whole: a
/// report, or the stream a command writes. Dropped before
/// [`NewFile::finish`] it leaves nothing, and the file that was at its name
/// as it was; where the new one cannot be removed, that is said on standard
/// error, unless [`NewFile::given_up`] was asked for it.
#[derive(Debug)]
pub struct NewFile {
    /// `None` once the file is finished or given up, as `staged` is.
    out: Option<BufWriter<File>>,
    staged: Option<Staged>,
    input: OutputGuard,
    /// What a failure could not take back.
    not_taken_back: Vec<String>,
}

impl NewFile {
    /// Makes the file for the output `path` of a run that reads `input`.
    ///
    /// # Errors
    /// When the file cannot be made, or `path` is the input.
    pub fn create(path: &Path, input: OutputGuard) -> io::Result<Self> {
        let (staged, file) = input.stage(path)?;
        Ok(Self {
            staged: Some(staged),
            out: Some(BufWriter::with_capacity(1 << 20, file)),
            input,
            not_taken_back: Vec::new(),
        })
    }

    /// Writes the last bytes out, and puts the file on the disk where it is to
    /// replace another: what can still fail of [`NewFile::finish`] is its name.
    /// Files of one run that end one by one are all made ready before the first
    /// of them is finished. One that is `cut` replaces none.
    ///
    /// # Errors
    /// When its bytes cannot be written, or do not get to the disk.
    pub fn ready(&mut self, cut: Option<Cut>) -> io::Result<()> {
        let mut ready = self.flush();
        let Some(staged) = &mut self.staged else {
            return ready;
        };
        if ready.is_ok() && cut.is_none() {
            ready = put_on_disk(std::slice::from_mut(staged))
                .map(|_| ())
                .map_err(|(_, e)| e);
        }
        ready.map_err(|e| writing(staged.asked(), e))
    }

    /// Ends the file: at its name, or beside it where it is `cut`.
    ///
    /// # Errors
    /// When its last bytes cannot be written, or its name cannot be had; the
    /// error of the second says where the file is.
    pub fn finish(&mut self, cut: Option<Cut>) -> io::Result<Delivered> {
        let flushed = self.flush();
        let staged = self.staged.as_ref().ok_or_else(ended)?;
        flushed.map_err(|e| writing(staged.asked(), e))?;
        self.out = None;
        let closed = self.staged.take().map(|staged| Closed::file(staged, false));
        let mut settled = self.input.settle(closed.into_iter().collect(), cut);
        match settled.error {
            Some(e) => {
                self.not_taken_back.extend(settled.lines);
                Err(e)
            }
            None => Ok(settled.delivered.remove(0)),
        }
    }

    /// Removes the file, unless it is finished. Hands over a line for what
    /// could not be taken back, for the error of the failure to carry
    /// ([`carrying`]), and keeps none.
    pub fn given_up(&mut self) -> Vec<String> {
        // closed first, which Windows needs
        self.out = None;
        let left = self.staged.take().and_then(Staged::discard);
        self.not_taken_back.extend(left);
        std::mem::take(&mut self.not_taken_back)
    }
}

/// The error of a [`NewFile`] used after its end.
fn ended() -> io::Error {
    io::Error::other("the file has ended")
}

impl Write for NewFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.as_mut().ok_or_else(ended)?.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.as_mut().ok_or_else(ended)?.flush()
    }
}

impl Drop for NewFile {
    #[allow(
        clippy::print_stderr,
        reason = "a file left behind is said, and a drop has no caller to tell"
    )]
    fn drop(&mut self) {
        for line in self.given_up() {
            eprintln!("{line}");
        }
    }
}

/// Bytes a file buffers before it writes: one file of every channel takes
/// what it always took, each file of a split output a quarter of it.
const BUFFER: usize = 4 << 20;
const MONO_BUFFER: usize = 1 << 20;
/// The standard library's own buffer, which a writer of large blocks takes.
const SMALL_BUFFER: usize = 8 << 10;

/// A failure whose output could not all be taken back: the error, and the
/// line of each file that could not be removed, as
/// [`oadec_spatial::remove_taken_back`] returns it (docs/output.md, *When
/// writing fails*). The command line says the lines on standard error
/// before the line of the error, and its exit code is that of the error.
///
/// It stands first in the chain of the error, in the place of the error it
/// carries: written in that error's words, with that error's source after
/// it, so that an error with lines is written as it would be without them,
/// `{:#}` too. [`causes`] goes through it to the error it stands for, for
/// what asks of what kind a cause is; [`not_taken_back`] finds the lines.
#[derive(Debug)]
pub struct NotTakenBack {
    lines: Vec<String>,
    error: anyhow::Error,
}

impl NotTakenBack {
    /// A line for each file that could not be taken back, in the order the
    /// run tried to remove them.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// The failure, as it would be without the lines.
    #[must_use]
    pub const fn error(&self) -> &anyhow::Error {
        &self.error
    }
}

impl std::fmt::Display for NotTakenBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, f)
    }
}

impl std::error::Error for NotTakenBack {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

/// `error`, carrying `lines` after any lines it carries already: what a
/// failure that took files back could not remove ([`NotTakenBack`]). An
/// error with no line to carry is `error` itself.
#[must_use]
pub fn carrying(error: anyhow::Error, lines: Vec<String>) -> anyhow::Error {
    if lines.is_empty() {
        return error;
    }
    // only a carrier on top takes them: a downcast would find one under a
    // context too, and take the context away
    let on_top = error.chain().next().is_some_and(|c| c.is::<NotTakenBack>());
    if !on_top {
        return anyhow::Error::new(NotTakenBack { lines, error });
    }
    match error.downcast::<NotTakenBack>() {
        Ok(mut carried) => {
            carried.lines.extend(lines);
            anyhow::Error::new(carried)
        }
        Err(error) => anyhow::Error::new(NotTakenBack { lines, error }),
    }
}

/// The lines `error` carries ([`NotTakenBack`]) in the order the run tried
/// to remove the files: those carried deeper in its chain were taken back
/// first. If an enclosing output tried the same file again, keep its first
/// warning.
#[must_use]
pub fn not_taken_back(error: &anyhow::Error) -> Vec<String> {
    let carried: Vec<&NotTakenBack> = error
        .chain()
        .filter_map(|c| c.downcast_ref::<NotTakenBack>())
        .collect();
    let mut seen = std::collections::HashSet::new();
    carried
        .into_iter()
        .rev()
        .flat_map(|c| &c.lines)
        .filter(|&line| {
            // This is the prefix of a warning from `remove_taken_back`.
            // The system's reason can change between attempts.
            line.strip_prefix("warning: ")
                .and_then(|warning| {
                    warning.rsplit_once(" could not be taken back after the failed write: ")
                })
                .is_none_or(|(file, _)| seen.insert(file))
        })
        .cloned()
        .collect()
}

/// The chain of `error`, as [`anyhow::Error::chain`] gives it, with the
/// cause a [`NotTakenBack`] stands for in its place: for what asks of what
/// kind a cause is.
pub fn causes(error: &anyhow::Error) -> impl Iterator<Item = &(dyn std::error::Error + 'static)> {
    error
        .chain()
        .map(|c| match c.downcast_ref::<NotTakenBack>() {
            Some(carried) => {
                let cause: &(dyn std::error::Error + 'static) = &**carried.error();
                cause
            }
            None => c,
        })
}

/// A file of samples, or a file of each channel, in the form asked for.
///
/// # The files it removes
///
/// The files are written beside the names asked for and take them, all
/// together, when the output is finished (docs/output.md, *When output files
/// open*): until then, and where it fails, the files that were there stay.
/// Partial output is kept beside its name ([`PcmFile::delivered`]).
///
/// A `PcmFile` removes the files it made itself, and no other, in these
/// cases only (docs/output.md, *When writing fails*):
///
/// - a call of [`PcmSink::begin`], [`PcmSink::write`] or [`PcmSink::finish`]
///   that fails: a file of a split output that cannot be made, a header,
///   a write or a close the system refuses. Every file made so far goes,
///   finished or not, and [`PcmFile::failed`] says so from then on; every
///   later `write` and `finish` returns an error and writes nothing;
/// - [`PcmSink::nothing`], which a decode calls where it refuses the
///   stream or the stream holds nothing;
/// - a `PcmFile` dropped while its files are still open, `finish` never
///   called: files that hold samples are closed and kept as partial, as a
///   decode that fails on its stream leaves them, and removed only where
///   closing one of them fails; files that hold none are removed.
///
/// A `PcmFile` finished, or dropped with its files closed, removes nothing.
/// A file it cannot remove stays; the line that says so is kept for
/// [`PcmFile::given_up`] to hand over, and a `PcmFile` dropped with
/// lines nobody took says them on standard error, where nothing else could
/// say them.
#[derive(Debug)]
pub struct PcmFile {
    path: PathBuf,
    form: PcmForm,
    input: OutputGuard,
    buffer: usize,
    /// The channels' names, as the decode gave them before the first frame.
    names: Vec<String>,
    /// The WAVE speaker bit of each channel, as the decode gave them.
    masks: Vec<u32>,
    /// The file, or the file of each channel once the first frame is in.
    outs: Vec<Output>,
    /// Every file, in the order of the channels: the names asked for, and
    /// once the output is finished the names the files have.
    made: Vec<PathBuf>,
    /// The files as they are written, beside those names, until the output
    /// is finished or taken back.
    staged: Vec<Staged>,
    /// Where the files ended up ([`PcmFile::delivered`]).
    delivered: Vec<Delivered>,
    /// Why the output is not the whole of what was asked for, where it is
    /// known to be not.
    cut: Option<Cut>,
    /// Samples were written.
    sampled: bool,
    /// Bytes handed over, and those of a sample of every channel.
    taken: u64,
    frame_bytes: u64,
    rate: u32,
    /// The member of the run the output is of ([`PcmFile::of_member`]).
    member: Option<u8>,
    converter: Option<Converter>,
    /// Bytes of a sample written.
    sample_bytes: usize,
    begun: bool,
    /// A WAVE file was closed as RF64.
    long_form: bool,
    /// Writing the output failed, and every file of it was taken back
    /// ([`PcmFile::failed`]).
    failed: bool,
    /// A line for each file that could not be taken back, until
    /// [`PcmFile::given_up`] hands them over.
    not_taken_back: Vec<String>,
    /// The sample of the stream the output begins at
    /// ([`PcmSink::first_sample`]).
    first_sample: u64,
    /// The label of a split output's file goes after the whole name
    /// ([`PcmFile::labels_after_the_name`]).
    labels_last: bool,
    /// The name ends in a label or a number that is no extension
    /// ([`PcmFile::ends_in_a_label`]).
    label_ends: bool,
    converted: Vec<u8>,
    lanes: Vec<Vec<u8>>,
}

impl PcmFile {
    /// Creates a headerless file, or a WAVE file whose header waits for the
    /// first frame, which says what the file holds.
    ///
    /// # Errors
    /// When the file cannot be created.
    pub fn create(path: &Path, wav: bool) -> Result<Self> {
        Self::create_as(
            path,
            PcmForm::of(if wav { Container::Wav } else { Container::Pcm }),
        )
    }

    /// An output of the form `form` at `path`. One file is created at
    /// once, and its header waits for the first frame; the files of a
    /// split output are made at the first frame, which says how many there
    /// are, and are named by the channels' labels ([`mono_file`]).
    ///
    /// # Errors
    /// When the file cannot be created.
    pub fn create_as(path: &Path, form: PcmForm) -> Result<Self> {
        Self::create_buffered(path, form, BUFFER)
    }

    /// As [`PcmFile::create_as`], for a writer that hands over large blocks
    /// of its own (the render's): the one file buffers no more than the
    /// standard small buffer, which a block larger than it passes by on its
    /// way to the file, as the render's file always did. Through a large
    /// buffer, the blocks of a WAVE file are written behind its header at
    /// offsets no block boundary is aligned to, which is measurably slower.
    ///
    /// # Errors
    /// When the file cannot be created.
    pub fn create_for_blocks(path: &Path, form: PcmForm) -> Result<Self> {
        Self::create_buffered(path, form, SMALL_BUFFER)
    }

    fn create_buffered(path: &Path, form: PcmForm, buffer: usize) -> Result<Self> {
        let mut out = Self::configured(path, form, OutputGuard::default(), buffer);
        if !form.split {
            out.open_single()
                .with_context(|| format!("creating {}", path.display()))?;
        }
        Ok(out)
    }

    /// Prepares a decode output without touching any destination. The
    /// first accepted frame's call to [`PcmSink::begin`] creates the files.
    pub fn deferred(path: &Path, form: PcmForm, input: OutputGuard) -> Self {
        Self::configured(path, form, input, BUFFER)
    }

    fn configured(path: &Path, form: PcmForm, input: OutputGuard, buffer: usize) -> Self {
        Self {
            path: path.to_path_buf(),
            form,
            input,
            buffer,
            names: Vec::new(),
            masks: Vec::new(),
            outs: Vec::new(),
            made: Vec::new(),
            staged: Vec::new(),
            delivered: Vec::new(),
            cut: None,
            sampled: false,
            taken: 0,
            frame_bytes: 1,
            rate: 0,
            member: None,
            converter: None,
            sample_bytes: 0,
            begun: false,
            long_form: false,
            failed: false,
            not_taken_back: Vec::new(),
            first_sample: 0,
            labels_last: false,
            label_ends: false,
            converted: Vec::new(),
            lanes: Vec::new(),
        }
    }

    fn open_single(&mut self) -> io::Result<()> {
        let (staged, file) = self.input.stage(&self.path)?;
        self.outs
            .push(Output::Raw(BufWriter::with_capacity(self.buffer, file)));
        self.staged.push(staged);
        self.made.push(self.path.clone());
        Ok(())
    }

    /// The files of a split output are named with the label after the
    /// whole name, as [`mono_file`] names those of a name without an
    /// extension, whatever the name ends in: the part `out.002` of an
    /// output named `out` writes `out.002.L`, where its `002` would be taken
    /// for an extension (`out.L.002`). Called before the first frame.
    pub fn labels_after_the_name(&mut self) {
        self.labels_last = true;
    }

    /// The name ends in what a decode put after a name without an
    /// extension, `film.p0` of `film`: partial output is `film.p0.partial`,
    /// and not `film.partial.p0`. The files of a split output of such a name
    /// end in their labels, or in it, and are the same.
    pub fn ends_in_a_label(&mut self) {
        self.label_ends = true;
    }

    /// The output is of the member `id` of a run that writes several beside
    /// one another.
    pub fn of_member(&mut self, id: u8) {
        self.member = Some(id);
    }

    /// Whether `.partial` goes at the end of the names of the files.
    fn partial_at_the_end(&self) -> bool {
        self.labels_last || self.label_ends || (self.form.split && self.path.extension().is_none())
    }

    /// The input of an output made without it.
    pub(crate) fn of_input(&mut self, input: &OutputGuard) {
        self.input = input.clone();
    }

    /// The form the output was made with.
    #[must_use]
    pub const fn form(&self) -> PcmForm {
        self.form
    }

    /// Where the files are, in the order of the channels, once the output
    /// is finished, and why where that is not at the names asked for: the
    /// one record of it, for whatever reports the run.
    #[must_use]
    pub fn delivered(&self) -> &[Delivered] {
        &self.delivered
    }

    /// The files are kept beside the names asked for, where they are.
    #[must_use]
    pub fn partial_said(&self) -> Option<String> {
        partial_said(&self.delivered)
    }

    /// The files, in the order of the channels of a split output: under the
    /// names asked for, and once the output is finished under those they
    /// have.
    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        &self.made
    }

    /// Whether a WAVE file of the output outgrew 4 GiB and was closed as
    /// RF64.
    #[must_use]
    pub const fn rf64(&self) -> bool {
        self.long_form
    }

    /// Whether writing the output failed: a write, the making of a file of
    /// a split output, or the closing of a file. Every file of it was taken
    /// back then, finished or not: a file a failed write leaves behind is
    /// not the whole decode, and would be taken for it.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }

    /// `r`, after taking every file back where it is a failure.
    fn failing<T>(&mut self, r: io::Result<T>) -> io::Result<T> {
        if r.is_err() {
            self.failed = true;
            self.take_back();
        }
        r
    }

    /// The time reference of the `bext` chunk of a WAVE file, where one is
    /// asked for.
    const fn bext(&self) -> Option<u64> {
        if self.form.bext && matches!(self.form.container, Container::Wav) {
            Some(self.first_sample)
        } else {
            None
        }
    }

    /// Closes the files, whatever closing them says, and removes them. A
    /// file that cannot be removed is kept to be said
    /// ([`PcmFile::given_up`]). Files that have their names already are no
    /// longer the output's to remove.
    fn take_back(&mut self) {
        // closed before they are removed, which Windows needs
        self.outs.clear();
        if !self.staged.is_empty() {
            self.made.clear();
        }
        for file in self.staged.drain(..) {
            self.not_taken_back.extend(file.discard());
        }
    }

    /// Closes the files: they are whole then and not yet under their names
    /// ([`PcmFile::finish_together`]).
    ///
    /// # Errors
    /// When a file cannot be closed; every file of the output is taken back
    /// then.
    pub fn seal(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("the output was taken back"));
        }
        let mut closed = Ok(());
        let mut outs = std::mem::take(&mut self.outs).into_iter().enumerate();
        for (k, out) in outs.by_ref() {
            match out.finish() {
                Ok(long) => self.long_form |= long,
                Err(e) => {
                    closed = Err(writing(&self.made[k], e));
                    break;
                }
            }
        }
        // the files after a failed one are closed, and taken back with it
        drop(outs);
        self.failing(closed)
    }

    /// Closes the files, and puts them on the disk where they are to replace
    /// others: what can still fail of [`PcmSink::finish`] is a name. Outputs
    /// that end one by one, and are taken back together where one of them
    /// cannot be written, are all made ready before the first of them is
    /// finished. One that is cut replaces none.
    ///
    /// # Errors
    /// When a file cannot be closed or its bytes do not get to the disk; every
    /// file of the output is taken back then.
    pub fn ready(&mut self) -> io::Result<()> {
        self.seal()?;
        if self.cut.is_some() || self.input.ending.is_inside_a_unit() {
            return Ok(());
        }
        let on_disk = put_on_disk(&mut self.staged)
            .map(|_| ())
            .map_err(|(k, e)| writing(self.staged[k].asked(), e));
        self.failing(on_disk)
    }

    /// Ends outputs of one input that make a whole together, the parts of a
    /// decode: every file takes its name, or, where one of them is cut short
    /// or the input ends inside a unit, every file is kept beside it as
    /// partial, and the files that were there stay ([`PcmFile::delivered`]).
    ///
    /// # Errors
    /// When a file cannot be closed or its bytes do not reach the disk:
    /// every file is taken back then. When a name cannot be had: the files
    /// are kept beside their names, and the error says where.
    pub fn finish_together(files: &mut [&mut Self]) -> io::Result<()> {
        let mut sealed = Ok(());
        for file in files.iter_mut() {
            sealed = sealed.and_then(|()| file.seal());
        }
        if sealed.is_err() {
            for file in files.iter_mut() {
                file.take_back();
            }
            return sealed;
        }
        let Some(first) = files.first() else {
            return Ok(());
        };
        let input = first.input.clone();
        let closed: Vec<Closed> = files
            .iter_mut()
            .flat_map(|file| {
                let at_the_end = file.partial_at_the_end();
                let staged = std::mem::take(&mut file.staged);
                staged
                    .into_iter()
                    .map(move |file| Closed::file(file, at_the_end))
            })
            .collect();
        let cut = input.cut(files.iter().find_map(|file| file.cut), &closed);
        if cut.is_some() && !files.iter().any(|file| file.sampled) {
            // nothing of the decode is in them
            for file in files.iter_mut() {
                file.made.clear();
            }
            let lines = closed.into_iter().flat_map(Closed::discard);
            files[0].not_taken_back.extend(lines);
            return Ok(());
        }
        if closed.is_empty() {
            return Ok(());
        }
        let settled = input.settle(closed, cut);
        // bytes that did not get to the disk are a failed write
        let failed = settled.error.is_some() && settled.delivered.is_empty();
        let mut delivered = settled.delivered.into_iter();
        for file in files.iter_mut() {
            file.failed = failed;
            file.delivered = delivered.by_ref().take(file.made.len()).collect();
            file.made = file.delivered.iter().map(|d| d.path.clone()).collect();
            input.record.written(
                file.member,
                WrittenOutput {
                    files: file.delivered.iter().map(Into::into).collect(),
                    samples: file.taken / file.frame_bytes,
                    rate: file.rate,
                    // what is not moved, a device, is partial all the same
                    cut: cut
                        .or_else(|| input.input_is_cut().then_some(Cut::Input))
                        .map(Reason::Cut),
                },
            );
        }
        files[0].not_taken_back.extend(settled.lines);
        settled.error.map_or(Ok(()), Err)
    }

    /// The output is given up, as a decode that fails gives it up: files
    /// that hold samples are closed and kept as partial, as a `PcmFile`
    /// dropped keeps them (a close that fails takes every file back), and
    /// files that hold none are removed. Hands over the line that says where
    /// the files kept are, and a line for each file a failure or
    /// [`PcmSink::nothing`] took back and could not remove, in the order it
    /// tried, and keeps none: the caller says them, before the error of the
    /// failure ([`carrying`]).
    pub fn given_up(&mut self) -> Vec<String> {
        if !self.staged.is_empty() {
            self.cut.get_or_insert(Cut::Decode);
            if PcmSink::finish(self).is_ok() {
                self.not_taken_back.extend(self.partial_said());
            }
        }
        std::mem::take(&mut self.not_taken_back)
    }

    /// What a conversion from floats to integers clipped, where there was
    /// one.
    #[must_use]
    pub fn clipping(&self) -> Option<Clipping> {
        self.converter.and_then(|c| c.clipping())
    }

    /// What a run says of the files of a split output, once they are made.
    #[must_use]
    pub fn files_said(&self) -> Option<String> {
        (self.form.split && !self.made.is_empty()).then(|| {
            let names: Vec<String> = self.made.iter().map(|p| p.display().to_string()).collect();
            format!(
                "split into {} mono file{}: {}",
                names.len(),
                if names.len() == 1 { "" } else { "s" },
                names.join(" ")
            )
        })
    }

    /// What a run says of the output after its summary: the files of a
    /// split output, where partial output is, and the samples a conversion
    /// clipped.
    #[must_use]
    pub fn said(&self) -> Vec<String> {
        self.files_said()
            .into_iter()
            .chain(self.partial_said())
            .chain(self.clipping().and_then(|c| c.said()))
            .collect()
    }

    /// Makes the file of each channel. A file that cannot be made is a
    /// failure of the output, which takes back the ones made before it
    /// ([`PcmFile::failed`]).
    fn open_split(&mut self, spec: WavSpec) -> io::Result<()> {
        let channels = usize::from(spec.channels);
        let labels = file_labels(&self.names, channels);
        let mut paths = Vec::with_capacity(labels.len());
        for label in &labels {
            let path = if self.labels_last {
                label_after(&self.path, label)
            } else {
                mono_file(&self.path, label)
            };
            self.input.check(&path)?;
            paths.push(path);
        }
        for (k, path) in paths.into_iter().enumerate() {
            let (staged, file) = self
                .input
                .stage(&path)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
            self.staged.push(staged);
            self.made.push(path);
            let raw = BufWriter::with_capacity(MONO_BUFFER, file);
            let mono = WavSpec {
                channels: 1,
                mask: mono_mask(&self.masks, spec.mask, channels, k),
                ..spec
            };
            let bext = self.bext();
            let out = Output::begin(raw, self.form.container, mono, bext)
                .map_err(|e| writing(&self.made[k], e))?;
            self.outs.push(out);
        }
        self.lanes = vec![Vec::new(); channels];
        Ok(())
    }
}

impl PcmSink for PcmFile {
    fn states_the_channels(&self) -> bool {
        self.form.container.states_the_channels()
    }

    fn splits(&self) -> bool {
        self.form.split
    }

    fn channel_names(&mut self, names: &[String], masks: &[u32]) {
        if !self.begun {
            self.names = names.to_vec();
            self.masks = masks.to_vec();
        }
    }

    fn begin(&mut self, spec: WavSpec) -> io::Result<()> {
        if self.begun {
            // the shape of a file is that of its first frame
            return Ok(());
        }
        self.begun = true;
        self.frame_bytes = (usize::from(spec.channels) * spec.sample.bytes()).max(1) as u64;
        self.rate = spec.rate;
        let written = self.form.written(spec);
        self.converter = Converter::new(spec.sample, written.sample);
        self.sample_bytes = written.sample.bytes();
        let begun = if self.form.split {
            self.open_split(written)
        } else {
            if self.outs.is_empty()
                && self.made.is_empty()
                && let Err(e) = self.open_single()
            {
                let e = io::Error::new(e.kind(), format!("creating {}: {e}", self.path.display()));
                return self.failing(Err(e));
            }
            match self.outs.pop() {
                Some(Output::Raw(raw)) => {
                    match Output::begin(raw, self.form.container, written, self.bext()) {
                        Ok(out) => {
                            self.outs.push(out);
                            Ok(())
                        }
                        Err(e) => Err(writing(&self.path, e)),
                    }
                }
                other => {
                    self.outs.extend(other);
                    Ok(())
                }
            }
        };
        self.failing(begun)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.sampled |= !bytes.is_empty();
        self.taken += bytes.len() as u64;
        let written = if self.failed {
            Err(io::Error::other("the output was taken back"))
        } else if !self.form.split && self.converter.is_none() {
            match self.outs.first_mut() {
                Some(out) => out.write(bytes).map_err(|e| writing(&self.path, e)),
                None => unreachable!("the output stays open until the pass ends"),
            }
        } else {
            self.write_shaped(bytes)
        };
        self.failing(written)
    }

    /// Closes the files and gives them their names
    /// ([`PcmFile::finish_together`]). An output taken back
    /// ([`PcmFile::failed`]) has none to close: finishing it fails, as
    /// writing to it does, so that no caller takes it for a decode written.
    fn finish(&mut self) -> io::Result<()> {
        Self::finish_together(&mut [self])
    }

    fn left_out(&mut self) {
        self.sampled = true;
    }

    fn ends_early(&mut self, why: Cut) {
        self.cut.get_or_insert(why);
    }

    fn nothing(&mut self) {
        self.take_back();
    }

    fn first_sample(&mut self, sample: u64) {
        if !self.begun {
            self.first_sample = sample;
        }
    }
}

impl Drop for PcmFile {
    /// A file still open, of a decode that failed on something other than
    /// writing it, is closed with the samples it holds and kept as partial;
    /// one whose closing fails is taken back with every other file of the
    /// output, as a failed [`PcmSink::finish`] takes them. What nobody was
    /// told of ([`PcmFile::given_up`]) is said here on standard error: there
    /// is no one to hand it to.
    #[allow(
        clippy::print_stderr,
        reason = "a file left behind is said, and a drop has no caller to tell"
    )]
    fn drop(&mut self) {
        for line in self.given_up() {
            eprintln!("{line}");
        }
    }
}

impl PcmFile {
    /// Writes the samples of a frame converted to the format asked for, to
    /// the one file or split to the file of each channel.
    fn write_shaped(&mut self, bytes: &[u8]) -> io::Result<()> {
        let bytes = match self.converter.as_mut() {
            Some(c) => {
                self.converted.clear();
                c.convert(bytes, &mut self.converted);
                &self.converted[..]
            }
            None => bytes,
        };
        if !self.form.split {
            return self.outs[0]
                .write(bytes)
                .map_err(|e| writing(&self.path, e));
        }
        let size = self.sample_bytes;
        let channels = self.lanes.len();
        if channels == 0 {
            return Err(io::Error::other(
                "samples came before the first frame said the channels",
            ));
        }
        for lane in &mut self.lanes {
            lane.clear();
        }
        for frame in bytes.chunks_exact(size * channels) {
            for (lane, sample) in self.lanes.iter_mut().zip(frame.chunks_exact(size)) {
                lane.extend_from_slice(sample);
            }
        }
        for (k, (out, lane)) in self.outs.iter_mut().zip(&self.lanes).enumerate() {
            out.write(lane).map_err(|e| writing(&self.made[k], e))?;
        }
        Ok(())
    }
}

/// In the tests, `path` made empty and held open for reading, writing
/// shared and deleting not: the code under test makes it again and writes
/// it, and cannot remove it, which only Windows refuses a removal for.
#[cfg(all(test, windows))]
pub(crate) fn held(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::write(path, b"").unwrap();
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(path)
        .unwrap()
}

/// In the tests, how the line of a file that could not be taken back
/// begins ([`oadec_spatial::remove_taken_back`]); the system's reason
/// follows. Only the tests on Windows can keep a file from being removed.
#[cfg(all(test, windows))]
pub(crate) fn not_taken_back_line(path: &Path) -> String {
    format!(
        "warning: {} could not be taken back after the failed write: ",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-output-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const MAX24: i32 = (1 << 23) - 1;
    const MIN24: i32 = -(1 << 23);

    /// The rule at and around full scale: +1.0 is one past the largest
    /// integer and clipped, -1.0 is the smallest, the largest float below
    /// 1.0 lands exactly, and half a step rounds to the even neighbour.
    #[test]
    fn floats_become_integers_by_rounding_to_even_and_clipping() {
        let step24 = 1.0 / 8_388_608.0_f32;
        assert_eq!(float_to_int(1.0, 24), (MAX24, true));
        assert_eq!(float_to_int(-1.0, 24), (MIN24, false));
        assert_eq!(float_to_int(1.0 - step24, 24), (MAX24, false));
        assert_eq!(float_to_int(-1.0 - step24, 24), (MIN24, true));
        assert_eq!(float_to_int(1.5, 24), (MAX24, true));
        assert_eq!(float_to_int(-3.0, 24), (MIN24, true));
        assert_eq!(float_to_int(0.5 * step24, 24), (0, false), "ties to even");
        assert_eq!(float_to_int(1.5 * step24, 24), (2, false), "ties to even");
        assert_eq!(float_to_int(2.5 * step24, 24), (2, false), "ties to even");
        assert_eq!(float_to_int(-0.5 * step24, 24), (0, false));
        assert_eq!(float_to_int(-1.5 * step24, 24), (-2, false));
        assert_eq!(float_to_int(0.75 * step24, 24), (1, false));
        assert_eq!(float_to_int(f32::NAN, 24), (0, false));
        assert_eq!(float_to_int(1.0, 32), (i32::MAX, true));
        assert_eq!(float_to_int(-1.0, 32), (i32::MIN, false));
        // the largest float below 1.0 is 1 - 2^-24: exact in 32 bits
        let below = 1.0 - 1.0 / 16_777_216.0_f32;
        assert_eq!(float_to_int(below, 32), (i32::MAX - 127, false));
        assert_eq!(float_to_int(0.5, 32), (1 << 30, false));
        assert_eq!(float_to_int(f32::INFINITY, 32), (i32::MAX, true));
        assert_eq!(float_to_int(f32::NEG_INFINITY, 32), (i32::MIN, true));
    }

    fn s24_bytes(values: &[i32]) -> Vec<u8> {
        let mut b = Vec::new();
        for &v in values {
            put_s24(&mut b, v);
        }
        b
    }

    /// 32-bit integers, which no decode makes, become 24-bit ones rounded
    /// to the nearest, a tie to the even one, the top 128 held at the
    /// largest; nothing is counted, since only floats are.
    #[test]
    fn thirty_two_bit_integers_round_to_twenty_four() {
        let input: Vec<u8> = [
            i32::MAX,
            i32::MAX - 127,
            i32::MAX - 128,
            i32::MIN,
            256,
            128,
            384,
        ]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
        let mut c = Converter::new(WavSample::Int32, WavSample::Int24).unwrap();
        let mut out = Vec::new();
        c.convert(&input, &mut out);
        assert_eq!(out, s24_bytes(&[MAX24, MAX24, MAX24, MIN24, 1, 0, 2]));
        assert!(c.clipping().is_none());
    }

    /// 24-bit integers become 32-bit ones and floats exactly, both ways
    /// back to what they were.
    #[test]
    fn twenty_four_bit_integers_convert_exactly() {
        let values = [0, 1, -1, MAX24, MIN24, 0x12_3456, -0x65_4321];
        let input = s24_bytes(&values);
        let mut c = Converter::new(WavSample::Int24, WavSample::Int32).unwrap();
        let mut out = Vec::new();
        c.convert(&input, &mut out);
        let ints: Vec<i32> = out.as_chunks::<4>().0.iter().map(|b| s32le(b)).collect();
        let shifted: Vec<i32> = values.iter().map(|v| v << 8).collect();
        assert_eq!(ints, shifted);
        assert!(c.clipping().is_none(), "nothing to clip from integers");
        let mut c = Converter::new(WavSample::Int24, WavSample::Float32).unwrap();
        let mut out = Vec::new();
        c.convert(&input, &mut out);
        let floats: Vec<f32> = out.as_chunks::<4>().0.iter().map(|b| f32le(b)).collect();
        for (&f, &v) in floats.iter().zip(&values) {
            assert_eq!(f64::from(f), f64::from(v) / 8_388_608.0, "{v}");
        }
        assert_eq!(floats[3], 1.0 - 1.0 / 8_388_608.0);
        assert_eq!(floats[4], -1.0);
        // and back: a float written from a 24-bit integer is that integer
        let mut back = Converter::new(WavSample::Float32, WavSample::Int24).unwrap();
        let mut again = Vec::new();
        back.convert(&out, &mut again);
        assert_eq!(again, input);
        assert_eq!(back.clipping().unwrap().samples, 0);
        assert!(Converter::new(WavSample::Int24, WavSample::Int24).is_none());
    }

    /// A conversion of floats counts what it clipped and the peak.
    #[test]
    fn a_conversion_counts_what_it_clips() {
        let floats = [0.25_f32, -1.0, 1.0, 1.5, -2.0, 0.0];
        let input: Vec<u8> = floats.iter().flat_map(|f| f.to_le_bytes()).collect();
        let mut c = Converter::new(WavSample::Float32, WavSample::Int32).unwrap();
        let mut out = Vec::new();
        c.convert(&input, &mut out);
        let ints: Vec<i32> = out.as_chunks::<4>().0.iter().map(|b| s32le(b)).collect();
        assert_eq!(
            ints,
            [1 << 29, i32::MIN, i32::MAX, i32::MAX, i32::MIN, 0],
            "-1.0 is in range"
        );
        let clipping = c.clipping().unwrap();
        assert_eq!(clipping.samples, 3);
        assert_eq!(clipping.peak, 2.0);
        assert_eq!(clipping.bits, 32);
        let mut c24 = Converter::new(WavSample::Float32, WavSample::Int24).unwrap();
        let mut out = Vec::new();
        c24.convert(&input, &mut out);
        assert_eq!(
            out,
            s24_bytes(&[1 << 21, MIN24, MAX24, MAX24, MIN24, 0]),
            "three bytes a sample"
        );
        assert_eq!(c24.clipping().unwrap().bits, 24);
        assert_eq!(c24.clipping().unwrap().samples, 3);
    }

    /// The gain said is the one that brings the peak inside the range,
    /// rounded down; nothing is said where nothing was clipped.
    #[test]
    fn the_gain_said_avoids_the_clip() {
        let c = Clipping {
            samples: 7,
            peak: 2.0,
            bits: 24,
        };
        assert_eq!(c.gain_db(), Some(-6.03));
        assert!((c.peak_dbfs().unwrap() - 6.0206).abs() < 1e-3);
        let line = c.said().unwrap();
        assert!(
            line.starts_with("warning: 7 samples clipped to 24-bit integers"),
            "{line}"
        );
        assert!(line.contains("peak +6.02 dBFS"), "{line}");
        assert!(line.contains("-6.03 dB or lower"), "{line}");
        for (peak, bits) in [(1.0_f32, 24), (1.0, 32), (1.2345, 24), (3.5, 32)] {
            let c = Clipping {
                samples: 1,
                peak,
                bits,
            };
            let g = 10f64.powf(c.gain_db().unwrap() / 20.0) as f32;
            assert!(!float_to_int(peak * g, bits).1, "{peak} {bits}");
            assert!(!float_to_int(-peak * g, bits).1, "{peak} {bits}");
            assert!(c.gain_db().unwrap() < 0.0);
        }
        // nothing clipped: no gain, and the peak said where there is one
        let none = Clipping {
            samples: 0,
            peak: 0.5,
            bits: 24,
        };
        assert!(none.said().is_none());
        assert_eq!(none.gain_db(), None);
        assert!((none.peak_dbfs().unwrap() + 6.0206).abs() < 1e-3);
        let silence = Clipping {
            samples: 0,
            peak: 0.0,
            bits: 32,
        };
        assert_eq!((silence.peak_dbfs(), silence.gain_db()), (None, None));
        let one = Clipping {
            samples: 1,
            peak: 1.0,
            bits: 32,
        };
        assert!(
            one.said()
                .unwrap()
                .starts_with("warning: 1 sample clipped to 32-bit")
        );
        assert_eq!(one.gain_db(), Some(-0.01));
    }

    /// The gain said avoids the clip however it is applied, as a 32-bit
    /// factor or in double precision, for every peak a sweep gives: each
    /// float from the first that clips on for 4096, every 97th float from
    /// there to 2.0 and every 9973rd to 16.0, and the peaks the old gain let
    /// clip. It is the largest such gain to within two hundredths: rounded
    /// down from the one that brings the peak to the largest float kept.
    #[test]
    fn the_gain_said_avoids_the_clip_for_every_peak() {
        let mut clipped = Vec::new();
        let mut far = Vec::new();
        let mut swept = 0;
        for bits in [24, 32] {
            let mut top = 1.0_f32;
            while float_to_int(top, bits).1 {
                top = f32::from_bits(top.to_bits() - 1);
            }
            let want = if bits == 24 { 23 } else { 24 };
            assert_eq!(top, 1.0 - 2f32.powi(-want), "{bits}");
            assert_eq!(top, largest_kept(bits));
            let first = f32::from_bits(top.to_bits() + 1);
            let mut peaks: Vec<f32> = (0..4096)
                .map(|k| f32::from_bits(first.to_bits() + k))
                .collect();
            peaks.extend(
                (first.to_bits()..2.0_f32.to_bits())
                    .step_by(97)
                    .map(f32::from_bits),
            );
            peaks.extend(
                (2.0_f32.to_bits()..16.0_f32.to_bits())
                    .step_by(9973)
                    .map(f32::from_bits),
            );
            peaks.extend([
                1.004_615_8,
                1.013_911_4,
                1.001_151_9,
                1.003_459_8,
                1.543_476_2,
                1.559_552_3,
                1.663_412_5,
            ]);
            swept += peaks.len();
            for &peak in &peaks {
                let c = Clipping {
                    samples: 1,
                    peak,
                    bits,
                };
                let db = c.gain_db().expect("a gain where a sample clipped");
                let gain = 10f64.powf(db / 20.0);
                let as_float = float_to_int(peak * gain as f32, bits).1
                    || float_to_int(-peak * gain as f32, bits).1;
                let as_double = float_to_int((f64::from(peak) * gain) as f32, bits).1
                    || float_to_int((-f64::from(peak) * gain) as f32, bits).1;
                if as_float || as_double {
                    clipped.push((bits, peak, db, as_float, as_double));
                }
                let exact = 20.0 * (f64::from(top) / f64::from(peak)).log10();
                if db > exact || db < exact - 0.02 {
                    far.push((bits, peak, db, exact));
                }
            }
        }
        assert!(
            clipped.is_empty() && far.is_empty(),
            "of {swept} peaks, {} clip with the gain said, as (bits, peak, dB, as a float, as a \
             double): {:?}; {} are said a gain past the largest or two hundredths below it, as \
             (bits, peak, dB, the gain to the largest float kept): {:?}",
            clipped.len(),
            &clipped[..clipped.len().min(12)],
            far.len(),
            &far[..far.len().min(6)]
        );
    }

    /// The files of a split output are named by the labels, before the
    /// extension or after a name without one, and never twice the same.
    #[test]
    fn a_mono_file_is_named_by_its_label() {
        assert_eq!(
            mono_file(Path::new("film.wav"), "L"),
            Path::new("film.L.wav")
        );
        assert_eq!(
            mono_file(Path::new("dir/film"), "Ltf"),
            Path::new("dir/film.Ltf")
        );
        assert_eq!(
            mono_file(Path::new("a.b.caf"), "obj3"),
            Path::new("a.b.obj3.caf")
        );
        let names: Vec<String> = ["L", "R", "L", "a/b", ""].map(String::from).to_vec();
        assert_eq!(
            file_labels(&names, 7),
            ["L", "R", "L-3", "a_b", "ch5", "ch6", "ch7"]
        );
    }

    /// No two channels are given one file, whatever the labels a caller of
    /// the library gives: one that already ends in the number another is
    /// given, one that is made the same by what a file name cannot hold, one
    /// that differs from another in case alone (one file where a file
    /// system does not tell case apart), and a label of `chN`.
    #[test]
    fn no_two_channels_are_given_one_file() {
        let labels = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|&n| n.to_string()).collect();
            file_labels(&names, names.len())
        };
        assert_eq!(labels(&["L-3", "L", "L"]), ["L-3", "L", "L-3-3"]);
        assert_eq!(labels(&["L", "L", "L-2"]), ["L", "L-2", "L-2-3"]);
        assert_eq!(labels(&["a b", "a_b", "a?b"]), ["a_b", "a_b-2", "a_b-3"]);
        assert_eq!(
            labels(&["L", "l", "LFE", "lfe"]),
            ["L", "l-2", "LFE", "lfe-4"]
        );
        assert_eq!(labels(&["ch2", ""]), ["ch2", "ch2-2"]);
        for names in [
            &["L-3", "L", "L", "", "l", "ch4", "a/b", "a_b"][..],
            &["", "", "", "-2", "-3"],
        ] {
            let got = labels(names);
            for (k, a) in got.iter().enumerate() {
                assert!(!a.is_empty(), "{names:?}: {got:?}");
                for b in &got[k + 1..] {
                    assert!(!a.eq_ignore_ascii_case(b), "{names:?}: {got:?}");
                }
            }
        }
    }

    /// A mono file carries the bit its channel has in the mask of the
    /// whole output, and none where that mask is not a full one.
    #[test]
    fn a_mono_file_carries_its_channels_bit() {
        let mask = 0x2D63F; // 7.1.4
        let bits: Vec<u32> = (0..12).map(|k| mono_mask(&[], mask, 12, k)).collect();
        assert_eq!(
            bits,
            [
                0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x200, 0x400, 0x1000, 0x4000, 0x8000, 0x20000
            ]
        );
        assert_eq!(mono_mask(&[], 0, 10, 3), 0);
        assert_eq!(
            mono_mask(&[], 0x3F, 8, 0),
            0,
            "a mask that names fewer channels"
        );
    }

    /// Where the decode gives each channel its bit, a mono file carries it
    /// although the whole output has none (9.1.6: the top middle and wide
    /// pairs have no bit, so the mask of the whole is 0); a channel without
    /// one, and a value that is no single bit, gives 0.
    #[test]
    fn a_mono_file_carries_its_own_bit_where_the_whole_has_none() {
        // L R C LFE Lrs Rrs Lss Rss Lw Rw Ltf Rtf Ltm Rtm Ltb Rtb
        let masks = [
            0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x200, 0x400, 0, 0, 0x1000, 0x4000, 0, 0, 0x8000,
            0x20000,
        ];
        let bits: Vec<u32> = (0..16).map(|k| mono_mask(&masks, 0, 16, k)).collect();
        assert_eq!(bits, masks);
        assert_eq!(
            mono_mask(&[0x3, 0x4], 0, 2, 0),
            0,
            "two bits are no channel"
        );
        // masks of another number of channels are not this output's
        assert_eq!(mono_mask(&[0x1], 0x3, 2, 1), 0x2);
    }

    /// A split output warns of the files that carry no bit, and of no other:
    /// the channels whose mono mask is 0, in the order written.
    #[test]
    fn a_split_output_names_the_files_without_a_bit() {
        let names: Vec<String> = ["L", "R", "Lw", "Rw", "LFE", "obj1"]
            .map(String::from)
            .to_vec();
        let masks = [0x1, 0x2, 0, 0, 0x8, 0x3];
        let unassigned: Vec<&str> = (0..names.len())
            .filter(|&k| mono_mask(&masks, 0, names.len(), k) == 0)
            .map(|k| names[k].as_str())
            .collect();
        assert_eq!(unassigned, ["Lw", "Rw", "obj1"]);
        assert_eq!(
            split_mask_warning(&names, &masks).as_deref(),
            Some(
                "WAVE has no channel mask bit for Lw, Rw, obj1; writing an unassigned mask in \
                 their files"
            )
        );
        assert_eq!(split_mask_warning(&names[..2], &masks[..2]), None);
    }

    fn spec(channels: u16, mask: u32, sample: WavSample) -> WavSpec {
        WavSpec {
            channels,
            rate: 48_000,
            mask,
            sample,
        }
    }

    /// A split output writes the file of each channel when the first frame
    /// says how many there are, each one channel of the samples, in the
    /// sample format asked for; a header for each.
    #[test]
    fn a_split_output_writes_a_file_of_each_channel() {
        let dir = temp("split");
        let name = dir.join("out.wav");
        let form = PcmForm {
            container: Container::Wav,
            sample: Some(WavSample::Int32),
            split: true,
            bext: false,
        };
        let mut file = PcmFile::create_as(&name, form).unwrap();
        assert!(!name.exists(), "nothing before the first frame");
        file.channel_names(&["L".into(), "R".into(), "C".into()], &[]);
        file.begin(spec(3, 0x7, WavSample::Int24)).unwrap();
        file.write(&s24_bytes(&[1, 2, 3, 4, 5, 6])).unwrap();
        file.write(&s24_bytes(&[7, 8, 9])).unwrap();
        file.finish().unwrap();
        let paths = file.paths().to_vec();
        assert_eq!(
            paths,
            ["out.L.wav", "out.R.wav", "out.C.wav"].map(|n| dir.join(n))
        );
        for (k, path) in paths.iter().enumerate() {
            let b = std::fs::read(path).unwrap();
            let hl = crate::decode::WAV_HEADER_LEN as usize;
            assert_eq!(u16::from_le_bytes([b[58], b[59]]), 1, "mono");
            assert_eq!(u16::from_le_bytes([b[70], b[71]]), 32, "bits");
            assert_eq!(
                u32::from_le_bytes(b[76..80].try_into().unwrap()),
                1 << k,
                "the channel's bit"
            );
            let data: Vec<i32> = b[hl..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| s32le(b))
                .collect();
            let k = k as i32;
            assert_eq!(data, [(1 + k) << 8, (4 + k) << 8, (7 + k) << 8]);
        }
        assert_eq!(file.said()[0].matches("out.").count(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An output that holds nothing leaves no file, split or not.
    #[test]
    fn nothing_takes_every_file_back() {
        let dir = temp("nothing");
        let one = dir.join("one.w64");
        let mut file = PcmFile::create_as(&one, PcmForm::of(Container::W64)).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        file.nothing();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let name = dir.join("two.caf");
        let mut split = PcmFile::create_as(
            &name,
            PcmForm {
                split: true,
                ..PcmForm::of(Container::Caf)
            },
        )
        .unwrap();
        split.channel_names(&["L".into(), "R".into()], &[0x1, 0x2]);
        split.begin(spec(2, 0x3, WavSample::Float32)).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        split.nothing();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A Wave64 file: the `riff` GUID and the file's size, `wave`, an
    /// extensible `fmt ` of 64 bytes, and the `data` chunk with its size
    /// counting its header, padded to eight bytes; closed when dropped.
    #[test]
    fn a_wave64_file_says_its_sizes_in_sixty_four_bits() {
        let dir = temp("w64");
        let path = dir.join("t.w64");
        {
            let mut file = PcmFile::create_as(&path, PcmForm::of(Container::W64)).unwrap();
            file.begin(spec(2, 0x3, WavSample::Int24)).unwrap();
            file.write(&s24_bytes(&[1, -1, 2, -2, 3, -3])).unwrap();
            // dropped without finish
        }
        let b = std::fs::read(dir.join("t.partial.w64")).unwrap();
        let u64_at = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        assert_eq!(b[..16], W64_RIFF);
        assert_eq!(u64_at(16), b.len() as u64);
        assert_eq!(b[24..40], w64_guid(b"wave"));
        assert_eq!(b[40..56], w64_guid(b"fmt "));
        assert_eq!(u64_at(56), 64);
        assert_eq!(u16::from_le_bytes([b[64], b[65]]), 0xFFFE);
        assert_eq!(u16::from_le_bytes([b[66], b[67]]), 2);
        assert_eq!(b[104..120], w64_guid(b"data"));
        assert_eq!(u64_at(120), 24 + 18);
        assert_eq!(&b[128..146], &s24_bytes(&[1, -1, 2, -2, 3, -3])[..]);
        assert_eq!(b.len(), 128 + 24, "padded to eight bytes");
        assert_eq!(W64_HEADER_LEN, 128);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A CAF file of a decode: little-endian samples of the format written,
    /// the layout of the mask, and the size patched on close.
    #[test]
    fn a_caf_file_of_a_decode_holds_the_samples_written() {
        let dir = temp("caf");
        let path = dir.join("t.caf");
        let mut file = PcmFile::create_as(
            &path,
            PcmForm {
                sample: Some(WavSample::Float32),
                ..PcmForm::of(Container::Caf)
            },
        )
        .unwrap();
        file.begin(spec(2, 0x3, WavSample::Int24)).unwrap();
        file.write(&s24_bytes(&[MIN24, 0x40_0000])).unwrap();
        file.finish().unwrap();
        let b = std::fs::read(&path).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(be32(32), 3, "little-endian float");
        assert_eq!(be32(48), 32);
        assert_eq!(&b[52..56], b"chan");
        assert_eq!(be32(68), 0x3);
        assert_eq!(i64::from_be_bytes(b[80..88].try_into().unwrap()), 4 + 8);
        assert_eq!(f32le(&b[92..96]), -1.0);
        assert_eq!(f32le(&b[96..100]), 0.5);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A form that asks for nothing writes the bytes it is handed: the
    /// file of `create` is the file it always was.
    #[test]
    fn a_plain_form_writes_the_bytes_handed_to_it() {
        let dir = temp("plain");
        let path = dir.join("t.pcm");
        let mut file = PcmFile::create(&path, false).unwrap();
        file.begin(spec(2, 0x3, WavSample::Float32)).unwrap();
        file.write(&[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        file.finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(file.clipping().is_none());
        assert!(file.said().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes `bytes` of 24-bit stereo to an output of `form` at `path` and
    /// finishes it; what failed, by step.
    fn write_through(path: &Path, form: PcmForm, bytes: usize) -> (PcmFile, Option<&'static str>) {
        let mut file = PcmFile::create_as(path, form).unwrap();
        file.channel_names(&["L".into(), "R".into()], &[0x1, 0x2]);
        if file.begin(spec(2, 0x3, WavSample::Int24)).is_err() {
            return (file, Some("begin"));
        }
        let block = vec![7u8; 6 << 10];
        let mut left = bytes;
        while left > 0 {
            let n = left.min(block.len());
            if file.write(&block[..n]).is_err() {
                return (file, Some("write"));
            }
            left -= n;
        }
        let failed = file.finish().is_err().then_some("finish");
        (file, failed)
    }

    /// A write that fails takes back every file of the output, whole or
    /// split, in every container and sample format, where it fails: at a
    /// write once the buffer is full, or at the close of a file the buffer
    /// held whole. The same output on a file that writes is kept.
    #[test]
    fn a_failed_write_takes_back_every_file_of_the_output() {
        let dir = temp("failed");
        let forms = [
            Container::Pcm,
            Container::Wav,
            Container::Caf,
            Container::W64,
        ]
        .into_iter()
        .flat_map(|container| {
            [None, Some(WavSample::Float32), Some(WavSample::Int32)]
                .into_iter()
                .flat_map(move |sample| {
                    [false, true].map(|split| PcmForm {
                        container,
                        sample,
                        split,
                        bext: container == Container::Wav,
                    })
                })
        });
        for form in forms {
            for (bytes, at) in [(600, "finish"), (6 << 20, "write")] {
                let name = format!("{FAILS_TO_WRITE}.{}", form.container.name());
                let (file, failed) = write_through(&dir.join(&name), form, bytes);
                assert_eq!(failed, Some(at), "{form:?} {bytes}");
                assert!(file.failed(), "{form:?}");
                assert!(file.paths().is_empty(), "{form:?}");
                drop(file);
                let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
                assert!(left.is_empty(), "{form:?} {bytes}: {left:?}");
                // and kept where the system writes it
                let (file, failed) = write_through(&dir.join("kept.out"), form, bytes);
                assert_eq!(failed, None, "{form:?}");
                assert!(!file.failed());
                let kept = file.paths().to_vec();
                assert_eq!(kept.len(), if form.split { 2 } else { 1 });
                drop(file);
                for path in kept {
                    assert!(path.exists(), "{}", path.display());
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The test hook looks at the file's own name only: an output in a
    /// directory whose name holds `fails-to-write` writes as any other.
    #[test]
    fn r11_p9_the_hook_looks_at_the_file_name_alone() {
        let dir = temp("hook").join(FAILS_TO_WRITE);
        std::fs::create_dir_all(&dir).unwrap();
        for split in [false, true] {
            let form = PcmForm {
                split,
                ..PcmForm::of(Container::Wav)
            };
            let (file, failed) = write_through(&dir.join("out.wav"), form, 6 << 20);
            assert_eq!(failed, None, "{split}");
            assert_eq!(file.paths().len(), if split { 2 } else { 1 });
            for path in file.paths() {
                assert!(path.exists(), "{}", path.display());
            }
            drop(file);
        }
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    /// A write or a close that fails names the file in its error, as a
    /// file that cannot be made is named: the one file of the output, or the
    /// file of the channel that failed of a split output, not the one before
    /// it; samples converted to another format as well.
    #[test]
    fn r11_p9_a_failed_write_names_its_file() {
        let dir = temp("named");
        for (split, sample) in [
            (false, None),
            (true, None),
            (false, Some(WavSample::Float32)),
        ] {
            for (bytes, at) in [(600, "finish"), (6 << 20, "write")] {
                let form = PcmForm {
                    split,
                    sample,
                    ..PcmForm::of(Container::Wav)
                };
                let (name, failing) = if split {
                    ("out.wav".to_string(), format!("out.{FAILS_TO_WRITE}.wav"))
                } else {
                    let one = format!("out.{FAILS_TO_WRITE}.wav");
                    (one.clone(), one)
                };
                let mut file = PcmFile::create_as(&dir.join(&name), form).unwrap();
                file.channel_names(&["L".into(), FAILS_TO_WRITE.into()], &[0x1, 0x2]);
                file.begin(spec(2, 0x3, WavSample::Int24)).unwrap();
                let (err, came) = match file.write(&vec![7u8; bytes]) {
                    Err(e) => (e, "write"),
                    Ok(()) => (file.finish().unwrap_err(), "finish"),
                };
                assert_eq!(came, at, "{split} {sample:?} {bytes}");
                let said = err.to_string();
                let want = format!("writing {}: ", dir.join(&failing).display());
                assert!(
                    said.starts_with(&want),
                    "{split} {sample:?} {bytes}: {said}"
                );
                assert_eq!(said.matches("writing ").count(), 1, "{said}");
                drop(file);
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The file of one channel of a split output that fails takes back the
    /// files of the others, which wrote: the output is the files together.
    #[test]
    fn one_failed_file_of_a_split_output_takes_back_the_others() {
        let dir = temp("failed-one");
        let form = PcmForm {
            split: true,
            ..PcmForm::of(Container::Wav)
        };
        let mut file = PcmFile::create_as(&dir.join("out.wav"), form).unwrap();
        file.channel_names(&["L".into(), FAILS_TO_WRITE.into(), "C".into()], &[]);
        file.begin(spec(3, 0x7, WavSample::Int24)).unwrap();
        file.write(&[1; 9 * 100]).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        assert!(file.finish().is_err());
        assert!(file.failed());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // nothing is written after it, and it is not finished as written
        assert!(file.write(&[1; 9]).is_err());
        assert!(file.finish().is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file of a split output that cannot be made takes back the ones
    /// made before it; a decode that fails on something else keeps what it
    /// wrote, closed with the samples it holds.
    #[test]
    fn a_file_that_cannot_be_made_takes_back_the_others_and_a_drop_keeps_them() {
        let dir = temp("unmade");
        std::fs::create_dir(dir.join("out.R.wav")).unwrap();
        let form = PcmForm {
            split: true,
            ..PcmForm::of(Container::Wav)
        };
        let mut file = PcmFile::create_as(&dir.join("out.wav"), form).unwrap();
        file.channel_names(&["L".into(), "R".into()], &[0x1, 0x2]);
        assert!(file.begin(spec(2, 0x3, WavSample::Int24)).is_err());
        assert!(file.failed());
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["out.R.wav"], "the directory alone");
        std::fs::remove_dir(dir.join("out.R.wav")).unwrap();
        // dropped open, as a decode that fails on its stream drops it
        let path = dir.join("kept.wav");
        {
            let mut file = PcmFile::create_as(&path, PcmForm::of(Container::Wav)).unwrap();
            file.begin(spec(2, 0x3, WavSample::Int24)).unwrap();
            file.write(&s24_bytes(&[1, 2])).unwrap();
        }
        assert!(!path.exists());
        let b = std::fs::read(dir.join("kept.partial.wav")).unwrap();
        let hl = crate::decode::WAV_HEADER_LEN as usize;
        assert_eq!(b.len(), hl + 6);
        assert_eq!(u32::from_le_bytes(b[hl - 4..hl].try_into().unwrap()), 6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The ids of the chunks of a WAVE file and the bodies, in order.
    fn wave_chunks(b: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut at = 12;
        let mut out = Vec::new();
        while at + 8 <= b.len() {
            let id: [u8; 4] = b[at..at + 4].try_into().unwrap();
            let size = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
            out.push((id, b[at + 8..(at + 8 + size).min(b.len())].to_vec()));
            at += 8 + size + size % 2;
        }
        out
    }

    /// A WAVE file of floats has a `fact` chunk between `fmt ` and `data`
    /// that counts the samples of each channel, finished or dropped, one
    /// file or split, with `bext` or without; a file of integers has none.
    /// A Wave64 file of floats has one too, its count 64 bits wide.
    #[test]
    fn r11_p4_a_file_of_floats_counts_its_samples_in_fact() {
        let dir = temp("fact");
        let floats: Vec<u8> = (0..12)
            .flat_map(|i| (i as f32 / 16.0).to_le_bytes())
            .collect();
        for sample in [WavSample::Float32, WavSample::Int24, WavSample::Int32] {
            for (split, bext, finish) in [
                (false, false, true),
                (false, true, true),
                (false, false, false),
                (true, false, true),
                (true, true, false),
            ] {
                let path = dir.join("f.wav");
                let mut form = PcmForm::of(Container::Wav);
                form.split = split;
                form.bext = bext;
                let mut file = PcmFile::create_as(&path, form).unwrap();
                file.begin(spec(3, 0x7, sample)).unwrap();
                let bytes = &floats[..12 * sample.bytes()];
                file.write(bytes).unwrap();
                if finish {
                    file.finish().unwrap();
                }
                let mut paths = file.paths().to_vec();
                drop(file);
                if !finish {
                    for path in &mut paths {
                        *path = oadec_spatial::staged::partial_name(path, false);
                    }
                }
                let channels = if split { 1 } else { 3 };
                let at = format!("{sample:?} split {split} bext {bext} finish {finish}");
                for path in &paths {
                    let b = std::fs::read(path).unwrap();
                    let c = wave_chunks(&b);
                    let ids: Vec<&[u8]> = c.iter().map(|(id, _)| &id[..]).collect();
                    let mut want: Vec<&[u8]> = vec![b"JUNK"];
                    if bext {
                        want.push(b"bext");
                    }
                    want.push(b"fmt ");
                    if sample.is_float() {
                        want.push(b"fact");
                    }
                    want.push(b"data");
                    assert_eq!(ids, want, "{at}");
                    let data = &c.last().unwrap().1;
                    let frames = data.len() / (channels * sample.bytes());
                    assert_eq!(frames, 12 / 3, "{at}");
                    if sample.is_float() {
                        let fact = &c[ids.len() - 2].1;
                        assert_eq!(fact[..], (frames as u32).to_le_bytes(), "{at}");
                    }
                    std::fs::remove_file(path).unwrap();
                }
            }
            // Wave64
            let path = dir.join("f.w64");
            let mut file = PcmFile::create_as(&path, PcmForm::of(Container::W64)).unwrap();
            file.begin(spec(3, 0x7, sample)).unwrap();
            file.write(&floats[..12 * sample.bytes()]).unwrap();
            file.finish().unwrap();
            drop(file);
            let b = std::fs::read(&path).unwrap();
            let u64_at = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
            // riff (16 + 8), wave (16), fmt (24 + 40), then fact or data
            let mut at = 104;
            if sample.is_float() {
                assert_eq!(b[at..at + 16], w64_guid(b"fact"), "{sample:?}");
                assert_eq!(u64_at(at + 16), W64_FACT_LEN);
                assert_eq!(u64_at(at + 24), 4, "frames");
                at += W64_FACT_LEN as usize;
            }
            assert_eq!(b[at..at + 16], w64_guid(b"data"), "{sample:?}");
            let data = 12 * sample.bytes() as u64;
            assert_eq!(u64_at(at + 16), 24 + data);
            let pad = (8 - data % 8) % 8;
            assert_eq!(u64_at(16), b.len() as u64);
            assert_eq!(b.len() as u64, at as u64 + 24 + data + pad);
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleanup_warns_once_per_file_across_output_sets() {
        let warning = |file, reason| {
            format!("warning: {file} could not be taken back after the failed write: {reason}")
        };
        let part = warning("part.002.wav", "sharing violation");
        let earlier = warning("part.wav", "access denied");
        let close = carrying(
            anyhow::anyhow!("closing the second part"),
            vec![part.clone()],
        );
        let all = carrying(
            close.context("split output"),
            vec![earlier.clone(), warning("part.002.wav", "access denied")],
        );
        assert_eq!(not_taken_back(&all), [part, earlier]);
    }

    /// An error that carries the lines of files not taken back is written
    /// as it was, `{:#}` too, and sorted into the kind it was: the lines
    /// are beside it, not in its words. Lines added later go after those it
    /// carries, whether it carries them on top or under a context added
    /// since; no line is no carrier.
    #[test]
    fn r12_p5_an_error_carries_its_lines_beside_it() {
        let io = || io::Error::new(io::ErrorKind::PermissionDenied, "writing x: denied");
        let plain = anyhow::Error::new(io()).context("decoding");
        let words = format!("{plain:#}");
        let carried = carrying(plain, vec!["a".into()]);
        assert_eq!(format!("{carried:#}"), words);
        assert_eq!(carried.to_string(), "decoding");
        assert_eq!(not_taken_back(&carried), ["a"]);
        let carried = carrying(carried, vec!["b".into()]);
        assert_eq!(not_taken_back(&carried), ["a", "b"]);
        assert_eq!(format!("{carried:#}"), words);
        let carried = carrying(carried.context("outer"), vec!["c".into()]);
        assert_eq!(not_taken_back(&carried), ["a", "b", "c"]);
        assert_eq!(format!("{carried:#}"), format!("outer: {words}"));
        let none = carrying(anyhow::Error::new(io()), Vec::new());
        assert!(none.is::<io::Error>());
        assert!(not_taken_back(&none).is_empty());
        // the cause it stands in for is still found, and sorted by
        let carried = carrying(anyhow::Error::new(io()), vec!["a".into()]);
        assert!(!carried.chain().any(|c| c.is::<io::Error>()));
        assert!(causes(&carried).any(|c| c.is::<io::Error>()));
        assert!(matches!(
            crate::calls::Error::from(carried),
            crate::calls::Error::Io(_)
        ));
        let refused = carrying(crate::calls::refusal("no"), vec!["a".into()]);
        assert!(matches!(
            crate::calls::Error::from(refused),
            crate::calls::Error::Refused(_)
        ));
        let none = carrying(crate::calls::no_stream("none"), vec!["a".into()]);
        assert!(matches!(
            crate::calls::Error::from(none),
            crate::calls::Error::NoStream(_)
        ));
    }

    /// A write that fails leaves the file that was there as it was, whole or
    /// split, at a write or at the close, even where a program holds it, and
    /// there is nothing to say of it.
    #[test]
    fn r19_p1_a_failed_write_leaves_the_file_that_was_there() {
        let dir = temp("failed-old");
        for split in [false, true] {
            for (bytes, at) in [(600, "finish"), (6 << 20, "write")] {
                let form = PcmForm {
                    split,
                    ..PcmForm::of(Container::Wav)
                };
                let path = dir.join(format!("{FAILS_TO_WRITE}.wav"));
                let old = if split {
                    dir.join(format!("{FAILS_TO_WRITE}.R.wav"))
                } else {
                    path.clone()
                };
                #[cfg(windows)]
                let hold = held(&old);
                std::fs::write(&old, b"old").unwrap();
                let (mut file, failed) = write_through(&path, form, bytes);
                assert_eq!(failed, Some(at), "{split} {bytes}");
                assert!(file.given_up().is_empty());
                drop(file);
                #[cfg(windows)]
                drop(hold);
                assert_eq!(std::fs::read(&old).unwrap(), b"old");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
                std::fs::remove_file(&old).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A new file that a program holds as the output is taken back stays, and
    /// is said once.
    #[cfg(windows)]
    #[test]
    fn r19_p1_a_new_file_that_cannot_be_removed_is_said() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held-new");
        let path = dir.join("o.wav");
        let mut file = PcmFile::create_as(&path, PcmForm::of(Container::Wav)).unwrap();
        file.begin(spec(1, 0x4, WavSample::Int24)).unwrap();
        file.write(&[1, 2, 3]).unwrap();
        let new = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        let hold = File::options()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(new.path())
            .unwrap();
        file.nothing();
        let lines = file.given_up();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with(&not_taken_back_line(&new.path())));
        assert!(file.given_up().is_empty());
        drop(hold);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A `PcmFile` or a `NewFile` dropped says on standard error what nobody
    /// took from it: where the samples it held are, and a new file that could
    /// not be removed, which only Windows refuses for being open. The test
    /// runs itself in a process of its own to read what it says there.
    #[test]
    fn r19_a_file_dropped_says_what_nobody_was_told() {
        const CHILD: &str = "OADEC_R19_DROPPED";
        let open = |path: &Path| {
            let mut file = PcmFile::create_as(path, PcmForm::of(Container::Wav)).unwrap();
            file.begin(spec(1, 0x4, WavSample::Int24)).unwrap();
            file.write(&[1, 2, 3]).unwrap();
            file
        };
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            drop(open(&dir.join("open.wav")));
            #[cfg(windows)]
            {
                let mut file = open(&dir.join("stays").join("o.wav"));
                let new = std::fs::read_dir(dir.join("stays")).unwrap().next();
                let _hold = held(&new.unwrap().unwrap().path());
                file.nothing();
                drop(file);
                let stays = dir.join("report");
                let report = NewFile::create(&stays.join("r.json"), OutputGuard::default());
                let new = std::fs::read_dir(stays).unwrap().next();
                let _hold = held(&new.unwrap().unwrap().path());
                drop(report.unwrap());
            }
            return;
        }
        let dir = temp("dropped");
        for folder in ["stays", "report"] {
            std::fs::create_dir(dir.join(folder)).unwrap();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "output::tests::r19_a_file_dropped_says_what_nobody_was_told",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, &dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        let partial = dir.join("open.partial.wav");
        assert!(partial.exists());
        let kept = format!(
            "warning: the output is partial (the decode could not go on): {}",
            partial.display()
        );
        let stays: Vec<PathBuf> = ["stays", "report"]
            .into_iter()
            .flat_map(|folder| std::fs::read_dir(dir.join(folder)).unwrap())
            .map(|new| new.unwrap().path())
            .collect();
        assert_eq!(stays.len(), if cfg!(windows) { 2 } else { 0 });
        #[cfg(windows)]
        let stays = stays.iter().map(|new| not_taken_back_line(new));
        #[cfg(not(windows))]
        let stays = std::iter::empty();
        for line in stays.chain([kept]) {
            assert_eq!(said.matches(&line).count(), 1, "{line}\n{said}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Of two guards put together each keeps its file, whichever comes first:
    /// from an output of its name, and from partial output kept beside one.
    #[test]
    fn r21_p11_two_guards_together_keep_both_files() {
        let dir = temp("two-guards");
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let kept = [file("o.partial.wav"), file("o.partial-2.wav")];
        // files made in one moment are not told apart where one is open
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt as _;
            let hour = std::time::Duration::from_secs(3600);
            let times = std::fs::FileTimes::new();
            let times = times.set_created(std::time::SystemTime::now() - hour);
            let file = File::options().write(true).open(&kept[1]).unwrap();
            file.set_times(times).unwrap();
        }
        let [first, second] = [&kept[0], &kept[1]].map(|p| OutputGuard::for_input(p).unwrap());
        let none = OutputGuard::default();
        for guard in [
            first.clone().and(second.clone()),
            second.and(none.clone()).and(first.clone()),
            none.and(first)
                .and(OutputGuard::for_input(&kept[1]).unwrap()),
        ] {
            for path in &kept {
                assert!(guard.check(path).is_err());
                assert!(guard.check_open_target(path).is_err());
                assert!(guard.create(path).is_err());
                assert!(NewFile::create(path, guard.clone()).is_err());
            }
            let mut new = NewFile::create(&dir.join("o.wav"), guard).unwrap();
            new.write_all(b"new").unwrap();
            let made = new.finish(Some(Cut::Decode)).unwrap().path;
            assert_eq!(made, dir.join("o.partial-3.wav"));
            std::fs::remove_file(made).unwrap();
            for path in &kept {
                let name = path.file_name().unwrap().to_str().unwrap();
                assert_eq!(std::fs::read(path).unwrap(), name.as_bytes());
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Round 22: a data stream of the input is the input, under whatever name
    /// its file has: none is made or written. Elsewhere, and of another file,
    /// such a name is as good as any.
    #[test]
    fn r22_p1_a_data_stream_of_the_input_is_the_input() {
        let dir = temp("input-streams");
        // one letter before the colon is a name here, and no drive
        for name in ["in.thd", "i"] {
            let input = dir.join(name);
            std::fs::write(&input, b"the stream").unwrap();
            let guard = OutputGuard::for_input(&input).unwrap();
            let moved = dir.join(if name == "i" { "m" } else { "moved" });
            std::fs::rename(&input, &moved).unwrap();
            let linked = dir.join("linked");
            std::fs::hard_link(&moved, &linked).unwrap();
            let of = |file: &Path, stream: &str| {
                let mut path = file.as_os_str().to_owned();
                path.push(stream);
                PathBuf::from(path)
            };
            std::fs::write(of(&moved, ":old"), b"an old stream").unwrap();
            let whole = of(&dir.canonicalize().unwrap(), "");
            let whole = whole.join(moved.file_name().unwrap());
            assert!(!cfg!(windows) || whole.to_string_lossy().starts_with(r"\\?\"));
            let mut upper = moved.file_name().unwrap().to_owned();
            upper.make_ascii_uppercase();
            for file in [&moved, &linked, &whole, &dir.join(upper)] {
                for stream in [":old", ":new"] {
                    let path = of(file, stream);
                    let asked = [
                        guard.check(&path),
                        guard.check_new_file(&path),
                        guard.check_sidecar(&path),
                        guard.create(&path).map(drop),
                        NewFile::create(&path, guard.clone()).map(drop),
                    ];
                    if cfg!(windows) {
                        for (k, asked) in asked.into_iter().enumerate() {
                            let why = asked.expect_err(&format!("{k}: {}", path.display()));
                            assert!(why.to_string().contains("is the input file"), "{k}: {why}");
                        }
                        let there = std::fs::read(&path).ok();
                        let old = (stream == ":old").then(|| b"an old stream".to_vec());
                        assert_eq!(there, old, "{}", path.display());
                    } else {
                        for asked in asked {
                            asked.unwrap();
                        }
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            let other = dir.join("other");
            std::fs::write(&other, b"another file").unwrap();
            made_before(&other);
            let free = of(&other, ":new");
            guard.check(&free).unwrap();
            guard.check_sidecar(&free).unwrap();
            NewFile::create(&free, guard.clone()).unwrap();
            guard.create(&free).unwrap();
            // no file has the name before the colon
            guard.check_sidecar(&dir.join("none:new")).unwrap();
            assert_eq!(std::fs::read(&moved).unwrap(), b"the stream");
            for file in [&linked, &moved] {
                std::fs::remove_file(file).unwrap();
            }
        }
        // the colon of a drive names no stream
        for (before, after) in [("m:", "ads"), ("m:", r"\a\b"), (r"\\?\m:", r"\a\b")] {
            let path = PathBuf::from(format!("{before}{after}"));
            assert_eq!(base_file(&path), path.as_path());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Gives the file at `path` a creation time of its own: Windows gives one
    /// to files made in one moment, and tells them apart by it.
    fn made_before(path: &Path) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt as _;
            let hour = std::time::Duration::from_secs(3600);
            let times = std::fs::FileTimes::new();
            let times = times.set_created(std::time::SystemTime::now() - hour);
            let file = File::options().write(true).open(path).unwrap();
            file.set_times(times).unwrap();
        }
        #[cfg(not(windows))]
        let _ = path;
    }

    /// `name` in `dir`, with its dots and spaces at the end as they are.
    fn as_it_is(dir: &Path, name: &str) -> PathBuf {
        dir.canonicalize().unwrap().join(name)
    }

    /// Whether every way to ask `guard` for the output `path`, and to make
    /// it, refuses it as the input.
    fn refused(guard: &OutputGuard, path: &Path) -> bool {
        let asked = [
            guard.check(path),
            guard.check_new_file(path),
            guard.check_sidecar(path),
            guard.create(path).map(drop),
            NewFile::create(path, guard.clone()).map(drop),
        ];
        let refused = asked.each_ref().map(|asked| {
            asked
                .as_ref()
                .is_err_and(|e| e.to_string().contains("is the input file"))
        });
        assert!(
            refused.iter().all(|r| *r == refused[0]),
            "{}: {asked:?}",
            path.display()
        );
        refused[0]
    }

    /// Round 22: where the input is a data stream, its file is the input too,
    /// and so are the other streams of it: writing over the file takes the
    /// stream with it. Elsewhere the two are two files.
    #[test]
    fn r22_p1_the_file_of_an_input_stream_is_the_input() {
        let dir = temp("input-is-a-stream");
        let at = |name: &str| dir.join(name);
        std::fs::write(at("carrier"), b"the file").unwrap();
        std::fs::write(at("carrier:in"), b"the stream").unwrap();
        let guard = OutputGuard::for_input(&at("carrier:in")).unwrap();
        for moved in [false, true] {
            let name = if moved { "moved" } else { "carrier" };
            if moved {
                std::fs::rename(at("carrier"), at("moved")).unwrap();
            }
            for asked in [name.to_string(), format!("{name}:other")] {
                assert_eq!(refused(&guard, &at(&asked)), cfg!(windows), "{asked}");
            }
            if cfg!(windows) {
                assert!(refused(&guard, &at(&format!("{name}:in"))));
                assert!(!at(&format!("{name}:other")).exists());
                let read = std::fs::read(at(&format!("{name}:in"))).unwrap();
                assert_eq!(read, b"the stream");
                assert_eq!(std::fs::read(at(name)).unwrap(), b"the file");
            } else {
                assert_eq!(std::fs::read(at("carrier:in")).unwrap(), b"the stream");
                std::fs::write(at("carrier"), b"the file").unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Round 22: dots and spaces before the colon of a data stream are of the
    /// name, and Windows takes them off a name that ends in them: the file of
    /// the stream is the one it is opened in, and not the one without them.
    #[test]
    fn r22_p1_a_dot_before_a_stream_is_of_the_name() {
        for end in [".", " ", ". ."] {
            let dir = temp("dots-before-a-stream");
            let plain = dir.join("in.thd");
            let ends = as_it_is(&dir, &format!("in.thd{end}"));
            std::fs::write(&plain, b"without").unwrap();
            made_before(&plain);
            let stream = dir.join(format!("in.thd{end}:ads"));
            let guard = OutputGuard::for_input(&plain).unwrap();
            // the other file is not there, and then it is
            for _ in 0..2 {
                assert!(!refused(&guard, &stream), "{end:?}");
                OutputGuard::check_distinct(&stream, &plain).unwrap();
            }
            assert_eq!(std::fs::read(&plain).unwrap(), b"without");
            assert!(!cfg!(windows) || ends.metadata().unwrap().is_file());
            // a folder that is made later
            let later = dir.join("later");
            let (of, without) = (format!("in.thd{end}:ads"), later.join("in.thd"));
            OutputGuard::check_distinct(&later.join(of), &without).unwrap();

            drop(guard);
            std::fs::write(&ends, b"with them").unwrap();
            let guard = OutputGuard::for_input(&ends).unwrap();
            assert_eq!(refused(&guard, &stream), cfg!(windows), "{end:?}");
            assert!(!refused(&guard, &dir.join("in.thd:ads")), "{end:?}");
            assert_eq!(std::fs::read(&ends).unwrap(), b"with them");
            std::fs::remove_dir_all(dir.canonicalize().unwrap()).unwrap();
        }
    }

    /// Round 22: an input that is read-only is the input all the same.
    #[cfg(windows)]
    #[test]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "Windows alone, where no other user can write for it"
    )]
    fn r22_p1_a_stream_of_a_read_only_input_is_the_input() {
        let dir = temp("read-only-input");
        let input = dir.join("in.thd");
        std::fs::write(&input, b"the stream").unwrap();
        let mut may = input.metadata().unwrap().permissions();
        may.set_readonly(true);
        std::fs::set_permissions(&input, may.clone()).unwrap();
        let guard = OutputGuard::for_input(&input).unwrap();
        let moved = dir.join("moved.thd");
        std::fs::rename(&input, &moved).unwrap();
        assert!(refused(&guard, &dir.join("moved.thd:ads")));
        may.set_readonly(false);
        std::fs::set_permissions(&moved, may).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Round 22: a link to a data stream of the input is the input, and so is
    /// the file of the stream an input leads to by a link.
    #[cfg(windows)]
    #[test]
    #[expect(clippy::print_stderr, reason = "says why it tests nothing")]
    fn r22_p1_a_link_to_a_data_stream_of_the_input_is_the_input() {
        let dir = temp("linked-streams");
        let input = dir.join("in.thd");
        std::fs::write(&input, b"the stream").unwrap();
        let stream = dir.join("in.thd:ads");
        std::fs::write(&stream, b"another").unwrap();
        let link = dir.join("link");
        if let Err(why) = std::os::windows::fs::symlink_file(&stream, &link) {
            // CI can make links: there this test must not pass untested.
            assert!(std::env::var_os("CI").is_none(), "no symbolic link: {why}");
            eprintln!("not tested, no symbolic link can be made here: {why}");
        } else {
            assert!(refused(&OutputGuard::for_input(&input).unwrap(), &link));
            assert!(refused(&OutputGuard::for_input(&link).unwrap(), &input));
            assert_eq!(std::fs::read(&stream).unwrap(), b"another");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file written whole that is given up is gone, and used no more; one
    /// that is finished stays when it is given up or dropped.
    #[test]
    fn r19_a_new_file_given_up_is_gone_and_a_finished_one_stays() {
        let dir = temp("new-given-up");
        let path = dir.join("r.json");
        let make = || {
            let mut file = NewFile::create(&path, OutputGuard::default()).unwrap();
            file.write_all(b"new").unwrap();
            file
        };
        let mut file = make();
        assert_eq!(file.given_up(), Vec::<String>::new());
        assert!(file.write_all(b"more").is_err() && file.ready(None).is_err());
        assert!(file.finish(None).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let mut file = make();
        assert_eq!(file.finish(None).unwrap().path, path);
        assert_eq!(file.given_up(), Vec::<String>::new());
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file that cannot be ended is taken back as it is ended: one that
    /// stays then is said once, to who asks. Only Windows keeps a file that is
    /// open.
    #[cfg(windows)]
    #[test]
    fn r19_a_new_file_that_cannot_be_ended_says_that_it_stays() {
        let dir = temp("not-ended");
        // to replace a file, its bytes have to get to the disk
        let path = dir.join("fails-to-sync");
        let mut file = NewFile::create(&path, OutputGuard::default()).unwrap();
        let new = std::fs::read_dir(&dir).unwrap().next().unwrap();
        let new = new.unwrap().path();
        std::fs::write(&path, b"old").unwrap();
        let hold = held(&new);
        assert!(file.finish(None).is_err());
        let lines = file.given_up();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(&not_taken_back_line(&new)),
            "{lines:?}"
        );
        assert_eq!(file.given_up(), Vec::<String>::new());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        drop(hold);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Of outputs that end together, one that cannot be closed takes back
    /// the others: none is left to be kept as partial.
    #[test]
    fn r19_p1_a_part_that_cannot_be_closed_takes_back_the_others() {
        let dir = temp("together");
        let mut parts = ["a".to_string(), format!("b.{FAILS_TO_WRITE}")].map(|name| {
            let path = dir.join(name + ".wav");
            let mut file = PcmFile::create_as(&path, PcmForm::of(Container::Wav)).unwrap();
            file.begin(spec(1, 0x4, WavSample::Int24)).unwrap();
            file.write(&[1, 2, 3]).unwrap();
            file
        });
        let [a, b] = &mut parts;
        assert!(PcmFile::finish_together(&mut [&mut *a, &mut *b]).is_err());
        assert!(a.given_up().is_empty() && b.given_up().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        drop(parts);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An output whose bytes do not get to the disk is taken back and says so,
    /// alone, split and of parts that end together; what was there stays, and
    /// it is not finished as written after that. Under new names nothing is
    /// put on the disk, and nothing fails. One that is whole and cannot have
    /// its name has not failed either.
    #[test]
    fn r19_p2_an_output_that_does_not_reach_the_disk_has_failed() {
        let dir = temp("no-disk");
        let names = ["a.wav".to_string(), format!("b.{FAILS_TO_SYNC}.wav")];
        for (split, count, old) in [
            (false, 1, true),
            (true, 1, true),
            (false, 2, true),
            (false, 2, false),
        ] {
            let case = format!("{split} {count} {old}");
            let form = PcmForm {
                split,
                ..PcmForm::of(Container::Wav)
            };
            let mut parts: Vec<PcmFile> = names[2 - count..]
                .iter()
                .map(|name| {
                    let mut file = PcmFile::create_as(&dir.join(name), form).unwrap();
                    file.channel_names(&["L".into(), "R".into()], &[0x1, 0x2]);
                    file.begin(spec(2, 0x3, WavSample::Int24)).unwrap();
                    file.write(&[7; 6]).unwrap();
                    file
                })
                .collect();
            let made: Vec<PathBuf> = parts.iter().flat_map(|f| f.paths().to_vec()).collect();
            for path in made.iter().filter(|_| old) {
                std::fs::write(path, b"old").unwrap();
            }
            let mut all: Vec<&mut PcmFile> = parts.iter_mut().collect();
            let ended = PcmFile::finish_together(&mut all);
            assert_eq!(ended.is_err(), old, "{case}");
            for file in &mut parts {
                assert_eq!(file.failed(), old, "{case}");
                assert_eq!(file.paths().is_empty(), old, "{case}");
                assert_eq!(file.finish().is_err(), old, "{case}");
                assert!(file.given_up().is_empty(), "{case}");
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), made.len());
            for path in &made {
                assert_eq!(std::fs::read(path).unwrap() == b"old", old, "{case}");
                std::fs::remove_file(path).unwrap();
            }
        }
        let path = dir.join("a.wav");
        let mut file = PcmFile::create_as(&path, PcmForm::of(Container::Wav)).unwrap();
        file.begin(spec(1, 0x4, WavSample::Int24)).unwrap();
        file.write(&[1, 2, 3]).unwrap();
        std::fs::create_dir(&path).unwrap();
        file.finish().unwrap_err();
        assert!(!file.failed());
        assert_eq!(file.paths(), [dir.join("a.partial.wav")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two names of one file are not taken for two files where another
    /// program keeps the file to itself, so that it cannot be told; nor are
    /// two files of one time that are both kept so. One that is, beside one
    /// that is not, is another file, whichever comes first.
    #[cfg(windows)]
    #[test]
    fn r19_p2_two_names_of_a_held_file_are_not_told_apart() {
        use std::os::windows::fs::{FileTimesExt as _, OpenOptionsExt as _};
        let dir = temp("held-alias");
        let [a, link, b] = ["a.json", "link.json", "b.json"].map(|name| dir.join(name));
        std::fs::write(&a, b"old").unwrap();
        std::fs::hard_link(&a, &link).unwrap();
        std::fs::write(&b, b"old").unwrap();
        let made = std::fs::FileTimes::new()
            .set_created(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30));
        for path in [&a, &b] {
            let file = File::options().write(true).open(path).unwrap();
            file.set_times(made).unwrap();
        }
        OutputGuard::check_distinct(&a, &link).unwrap_err();
        OutputGuard::check_distinct(&a, &b).unwrap();
        for share in [0x0, 0x4, 0x2 | 0x4] {
            let hold = |path: &Path| {
                let mut options = File::options();
                options.read(true).share_mode(share).open(path).unwrap()
            };
            let one = hold(&a);
            for (x, y) in [(&a, &link), (&link, &a)] {
                let e = OutputGuard::check_distinct(x, y).unwrap_err().to_string();
                assert!(e.contains("a.json") && e.contains("link.json"), "{e}");
            }
            for (x, y) in [(&a, &b), (&b, &a), (&link, &b)] {
                OutputGuard::check_distinct(x, y).unwrap();
            }
            let both = hold(&b);
            OutputGuard::check_distinct(&a, &b).unwrap_err();
            drop((one, both));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A report that is moved onto its name may be held by another program
    /// before the decode; one that is written in place may not.
    #[cfg(windows)]
    #[test]
    fn r19_p1_only_a_report_written_in_place_is_refused_where_it_is_held() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held-report");
        let path = dir.join("report.json");
        std::fs::write(&path, b"old").unwrap();
        let holding = File::options()
            .read(true)
            .share_mode(0x1)
            .open(&path)
            .unwrap();
        let guard = OutputGuard::default();
        guard.check_new_file(&path).unwrap();
        guard.check_sidecar(&path).unwrap_err();
        drop(holding);
        guard.check_sidecar(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Input in memory tells its end as a file
    /// of it does.
    #[test]
    fn r19_p1_input_in_memory_tells_where_it_ends() {
        use crate::source::Source;
        let stream = include_bytes!("../../oadec-cli/tests/fixtures/truehd-51-88k.thd");
        for (cut, short) in [(0, false), (5, true)] {
            let bytes = &stream[..stream.len() - cut];
            let whole = Source::memory("stream", bytes.to_vec());
            let guard = whole.output_guard().unwrap();
            assert_eq!(guard.ending.is_inside_a_unit(), short, "{cut}");
        }
    }

    /// An output given up while it is open is closed and kept beside its
    /// name, which is said once, and one without a sample leaves nothing.
    /// Its record says what was asked for, where it is and why. One that was
    /// finished is not touched by what comes after.
    #[test]
    fn r19_p1_an_output_given_up_is_kept_as_partial() {
        let dir = temp("given-up");
        let path = dir.join("open.wav");
        let partial = dir.join("open.partial.wav");
        std::fs::write(&path, b"old").unwrap();
        let open = |samples: &[u8]| {
            let mut file = PcmFile::create_as(&path, PcmForm::of(Container::Wav)).unwrap();
            file.begin(spec(1, 0x4, WavSample::Int24)).unwrap();
            file.write(samples).unwrap();
            file
        };
        let mut file = open(&[]);
        assert!(file.given_up().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let mut file = open(&[1, 2, 3]);
        let want = format!(
            "warning: the output is partial (the decode could not go on): {}",
            partial.display()
        );
        assert_eq!(file.given_up(), [want]);
        assert!(file.given_up().is_empty());
        assert_eq!(
            file.delivered(),
            [Delivered {
                asked: path.clone(),
                path: partial.clone(),
                partial: Some(Cut::Decode),
            }]
        );
        assert!(file.paths() == [partial.clone()] && !file.failed());
        file.nothing();
        drop(file);
        assert!(partial.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let mut file = open(&[1, 2, 3]);
        file.finish().unwrap();
        file.nothing();
        assert_eq!(file.given_up(), Vec::<String>::new());
        assert_eq!(file.delivered()[0].partial, None);
        drop(file);
        assert_ne!(std::fs::read(&path).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod past_four_gibibytes {
    use super::*;

    /// Past 4 GiB a Wave64 and a CAF file say their sizes in 64 bits: 4.5 GiB
    /// of samples written as a decode writes them, the sizes read back, and
    /// each file deleted as soon as it is read. Slow and large, so run by
    /// hand: `cargo test --release -p oadec-engine --lib -- --ignored past_four`.
    #[test]
    #[ignore = "writes 4.5 GiB to each of two files"]
    fn wave64_and_caf_say_sizes_past_four_gibibytes() {
        use std::io::Read as _;
        let dir = std::env::temp_dir().join(format!("oadec-output-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 24-bit stereo, six bytes a frame: 768 blocks of 6 MiB
        let block: Vec<u8> = (0..6u32 << 20).map(|i| (i % 251) as u8).collect();
        let blocks = 768u64;
        let data = blocks * block.len() as u64;
        assert!(data > 1 << 32);
        for container in [Container::W64, Container::Caf] {
            let path = dir.join(format!("big.{}", container.name()));
            let mut file = PcmFile::create_as(&path, PcmForm::of(container)).unwrap();
            file.begin(WavSpec {
                channels: 2,
                rate: 48_000,
                mask: 0x3,
                sample: WavSample::Int24,
            })
            .unwrap();
            for _ in 0..blocks {
                file.write(&block).unwrap();
            }
            file.finish().unwrap();
            let len = std::fs::metadata(&path).unwrap().len();
            let mut head = vec![0; 256];
            std::fs::File::open(&path)
                .unwrap()
                .read_exact(&mut head)
                .unwrap();
            std::fs::remove_file(&path).unwrap();
            let u64_le = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());
            match container {
                Container::W64 => {
                    assert_eq!(u64_le(16), len, "riff: the size of the file");
                    assert_eq!(head[104..120], w64_guid(b"data"));
                    assert_eq!(u64_le(120), 24 + data, "data: header and samples");
                    assert_eq!(len, W64_HEADER_LEN + data, "no pad: 6 MiB blocks");
                }
                Container::Caf => {
                    // caff, desc (12 + 32), chan (12 + 12), then data
                    assert_eq!(&head[..4], b"caff");
                    assert_eq!(&head[76..80], b"data");
                    let size = i64::from_be_bytes(head[80..88].try_into().unwrap());
                    assert_eq!(size, 4 + data as i64, "edit count and samples");
                    assert_eq!(len, 88 + 4 + data);
                }
                Container::Pcm | Container::Wav => unreachable!(),
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A WAVE file of floats past 4 GiB becomes RF64: `ds64` counts the
    /// samples of each channel, and `fact` says `0xFFFFFFFF`, to look
    /// there; a Wave64 file of floats counts them in its `fact`. By hand:
    /// `cargo test --release -p oadec-engine --lib -- --ignored past_four`.
    #[test]
    #[ignore = "writes 4.5 GiB to each of two files"]
    fn r11_p4_floats_past_four_gibibytes_say_their_count() {
        use std::io::Read as _;
        let dir = std::env::temp_dir().join(format!("oadec-output-bigf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // float stereo, eight bytes a frame: 768 blocks of 6 MiB
        let block: Vec<u8> = (0..6u32 << 20).map(|i| (i % 251) as u8 & 0x3F).collect();
        let blocks = 768u64;
        let data = blocks * block.len() as u64;
        let frames = data / 8;
        for container in [Container::Wav, Container::W64] {
            let path = dir.join(format!("bigf.{}", container.name()));
            let mut file = PcmFile::create_as(&path, PcmForm::of(container)).unwrap();
            file.begin(WavSpec {
                channels: 2,
                rate: 48_000,
                mask: 0x3,
                sample: WavSample::Float32,
            })
            .unwrap();
            for _ in 0..blocks {
                file.write(&block).unwrap();
            }
            file.finish().unwrap();
            let mut head = vec![0; 256];
            std::fs::File::open(&path)
                .unwrap()
                .read_exact(&mut head)
                .unwrap();
            std::fs::remove_file(&path).unwrap();
            let u32_le = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
            let u64_le = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());
            match container {
                Container::Wav => {
                    assert_eq!(&head[..4], b"RF64");
                    assert_eq!(&head[12..16], b"ds64");
                    assert_eq!(u64_le(28), data, "ds64: data size");
                    assert_eq!(u64_le(36), frames, "ds64: sample count");
                    // RF64, ds64 (8 + 28), fmt (8 + 40), then fact
                    assert_eq!(&head[96..100], b"fact");
                    assert_eq!(u32_le(100), 4);
                    assert_eq!(u32_le(104), u32::MAX, "fact: see ds64");
                    assert_eq!(&head[108..112], b"data");
                    assert_eq!(u32_le(112), u32::MAX);
                }
                Container::W64 => {
                    assert_eq!(head[104..120], w64_guid(b"fact"));
                    assert_eq!(u64_le(128), frames, "fact: 64 bits");
                    assert_eq!(head[136..152], w64_guid(b"data"));
                    assert_eq!(u64_le(152), 24 + data);
                }
                Container::Pcm | Container::Caf => unreachable!(),
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
