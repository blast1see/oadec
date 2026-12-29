//! The headers of the two audio files: the CAF of a DAMF set, and the chunks
//! of a WAVE file. The samples are never read.

use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

use super::{
    CheckError, Finding, MAX_CHANNELS, MAX_CHUNKS, Report, Rule, read_up_to, reading, too_many,
    unsupported,
};

/// The length of `file`, which is left at its start.
pub(super) fn length(file: &mut impl Seek) -> std::io::Result<u64> {
    let end = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    Ok(end)
}

/// The `N` bytes at `at`, zeros past the end of the file.
fn bytes_at<const N: usize>(
    file: &mut (impl Read + Seek),
    at: u64,
) -> std::io::Result<([u8; N], usize)> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(at))?;
    let read = read_up_to(file, &mut bytes)?;
    Ok((bytes, read))
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("two bytes"))
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

/// Reads the CAF file of a DAMF set (Apple's Core Audio Format specification:
/// `caff`, version 1, then chunks of a 64-bit size) into `report`. Gives where
/// its samples are, if they are coded as those of a DAMF set.
pub(super) fn read_caf(
    file: &mut (impl Read + Seek),
    report: &mut Report,
) -> Result<Option<Samples>, CheckError> {
    let failed = reading("audio file");
    let end = length(file).map_err(&failed)?;
    let format = |message: String| Finding::new(Rule::AudioFormat, "audio", message);
    let size = |message: String| Finding::new(Rule::AudioSize, "audio", message);
    let (head, _) = bytes_at::<8>(file, 0).map_err(&failed)?;
    if head != *b"caff\0\x01\0\0" {
        report.add(format("it is not a CAF file of version 1".into()));
        return Ok(None);
    }
    let mut at = 8;
    let mut desc = None;
    let mut data = None;
    let mut chunks = 0;
    while at < end {
        chunks += 1;
        if chunks > MAX_CHUNKS {
            return Err(too_many("chunks of the audio file", MAX_CHUNKS));
        }
        let (head, read) = bytes_at::<12>(file, at).map_err(&failed)?;
        let left = end - at;
        at += 12;
        let said = i64::from_be_bytes(head[4..].try_into().expect("eight bytes"));
        let name = &head[..4];
        if (name == b"data" && data.is_some()) || (name == b"desc" && desc.is_some()) {
            report.add(Finding::new(
                Rule::Syntax,
                "audio",
                format!("it has a second {:?} chunk", String::from_utf8_lossy(name)),
            ));
        } else if name == b"data" {
            // the samples follow a four-byte edit count
            let held = end.saturating_sub(at + 4);
            let bytes = match said {
                -1 => {
                    report.add(size(
                        "the data chunk has no size (-1): the file was never closed".into(),
                    ));
                    held
                }
                _ if u64::try_from(said).is_ok_and(|n| n >= 4 && n <= end - at.min(end)) => {
                    said.unsigned_abs() - 4
                }
                _ => {
                    report.add(size(format!(
                        "the data chunk says {said} bytes, and the file has {} for it",
                        end.saturating_sub(at)
                    )));
                    held
                }
            };
            data = Some((at + 4, bytes));
        } else if name == b"desc" {
            // one of another size is none: what is after it is not read as it
            desc = Some(match said {
                32 => bytes_at::<32>(file, at).map_err(&failed)?,
                _ => ([0; 32], 0),
            });
        }
        match u64::try_from(said) {
            Ok(n) if read == 12 && n <= end - at.min(end) => at += n,
            // the last chunk of the file, told above
            _ if name == b"data" => break,
            _ => {
                report.add(size(format!(
                    "the {left} bytes from byte {} on are no chunk of the file",
                    at - 12
                )));
                break;
            }
        }
    }
    let Some((desc, 32)) = desc else {
        report.add(format(
            "it has no desc chunk of 32 bytes, which says its format".into(),
        ));
        return Ok(None);
    };
    let rate = f64::from_be_bytes(desc[..8].try_into().expect("eight bytes"));
    let [flags, packet, per_packet, channels, bits] = [12, 16, 20, 24, 28].map(|i| be32(&desc, i));
    if rate.fract() == 0.0 && rate >= 1.0 && rate <= f64::from(u32::MAX) {
        report.sample_rate = Some(rate as u32);
    } else {
        report.add(format(format!("its sample rate is {rate}")));
    }
    if channels > MAX_CHANNELS {
        return Err(too_many("audio channels", MAX_CHANNELS));
    }
    report.channels = Some(channels);
    let little = flags == 2;
    let mut usual = false;
    if desc[8..12] != *b"lpcm" || !matches!(flags, 0 | 2) || bits != 24 || per_packet != 1 {
        let coding = if desc[8..12] != *b"lpcm" {
            "samples that are not linear PCM".to_owned()
        } else if per_packet != 1 {
            format!("packets of {per_packet} frames, where linear PCM has one")
        } else if flags > 3 {
            format!("samples of format flags {flags:#x}, of which only 1 and 2 are known")
        } else {
            format!(
                "{bits}-bit {}-endian {}",
                if flags & 2 == 0 { "big" } else { "little" },
                if flags & 1 == 0 { "integers" } else { "floats" }
            )
        };
        report.add(format(format!(
            "it holds {coding}; a DAMF set has 24-bit integers"
        )));
    } else if u64::from(packet) != 3 * u64::from(channels) || channels == 0 {
        report.add(format(format!(
            "it says {packet} bytes for a frame of {channels} channels of 24 bits"
        )));
    } else {
        usual = true;
        if little {
            report.add(Finding::new(
                Rule::LittleEndian,
                "audio",
                "its samples are little-endian, as it says itself; those of a DAMF set are big-endian, and not every reader looks",
            ));
        }
    }
    let Some((at, data)) = data else {
        report.add(size("it has no data chunk".into()));
        return Ok(None);
    };
    // the columns are told by the channel count, whatever the packet says
    let frame = u64::from(channels) * u64::from(bits.div_ceil(8));
    if frame > 0 && per_packet == 1 {
        report.frames = Some(data / frame);
        if !data.is_multiple_of(frame) {
            report.add(size(format!(
                "its {data} bytes of samples are no whole number of frames of {channels} channels"
            )));
        }
    }
    Ok(usual.then_some(Samples {
        at,
        channels: channels as usize,
        little,
        frames: report.frames.unwrap_or_default(),
    }))
}

/// Bytes a frame of a DAMF set has for a channel.
const SAMPLE: usize = crate::caf::BYTES_PER_SAMPLE as usize;

/// The samples of the audio of a DAMF set.
#[derive(Debug)]
pub(super) struct Samples {
    /// The first byte of them.
    at: u64,
    channels: usize,
    /// The least significant byte of a sample is first.
    little: bool,
    pub(super) frames: u64,
}

impl Samples {
    /// The highest magnitude in each of `stretches`, a column and its frames,
    /// which come in the order they begin. What lies in none is not read, and
    /// what lies in several is read once.
    pub(super) fn peaks(
        &self,
        file: &mut (impl Read + Seek),
        stretches: &[(usize, Range<u64>)],
    ) -> std::io::Result<Vec<u32>> {
        let mut peaks = vec![0; stretches.len()];
        let frame = self.channels * SAMPLE;
        let mut block = vec![0; ((1 << 18) / frame).max(1) * frame];
        let mut open: Vec<usize> = Vec::new();
        let mut next = 0;
        let mut now = 0;
        let mut placed = None;
        loop {
            open.retain(|&k| stretches[k].1.end > now);
            if open.is_empty() {
                match stretches.get(next) {
                    Some((_, frames)) => now = now.max(frames.start),
                    None => return Ok(peaks),
                }
            }
            while let Some((_, frames)) = stretches.get(next).filter(|(_, f)| f.start <= now) {
                if frames.end > now {
                    open.push(next);
                }
                next += 1;
            }
            let end = open.iter().map(|&k| stretches[k].1.end);
            let until = end
                .chain(stretches.get(next).map(|(_, f)| f.start))
                .fold(now + (block.len() / frame) as u64, u64::min);
            let bytes = &mut block[..(until - now) as usize * frame];
            if placed != Some(now) {
                file.seek(SeekFrom::Start(self.at + now * frame as u64))?;
            }
            file.read_exact(bytes)?;
            placed = Some(until);
            for &k in &open {
                let column = stretches[k].0 * SAMPLE;
                let peak = bytes
                    .chunks_exact(frame)
                    .map(|frame| {
                        let sample = &frame[column..column + SAMPLE];
                        let (high, low) = if self.little { (2, 0) } else { (0, 2) };
                        (i32::from_be_bytes([sample[high], sample[1], sample[low], 0]) >> 8)
                            .unsigned_abs()
                    })
                    .max();
                peaks[k] = peaks[k].max(peak.unwrap_or_default());
            }
            now = until;
        }
    }
}

/// Where a chunk is: its first byte and its length.
pub(super) type Place = (u64, u64);

/// The chunks of an ADM BWF file that are read.
#[derive(Debug, Default)]
pub(super) struct Wave {
    pub(super) axml: Option<Place>,
    pub(super) chna: Option<Place>,
    /// Bits of a sample, where a `fmt ` chunk says them.
    pub(super) bits: Option<u16>,
}

/// Reads the chunks of a WAVE file (RIFF, or RF64 and BW64 with the sizes in
/// `ds64`: EBU Tech 3306, ITU-R BS.2088) into `report`.
pub(super) fn read_wave(
    file: &mut (impl Read + Seek),
    report: &mut Report,
) -> Result<Wave, CheckError> {
    let failed = reading("wave file");
    let end = length(file).map_err(&failed)?;
    let size = |message: String| Finding::new(Rule::AudioSize, "wave", message);
    let (head, _) = bytes_at::<12>(file, 0).map_err(&failed)?;
    if !matches!(&head[..4], b"RIFF" | b"RF64" | b"BW64") || head[8..] != *b"WAVE" {
        return Err(unsupported("it is not a WAVE file"));
    }
    let long = head[..4] != *b"RIFF";
    let mut whole = u64::from(le32(&head, 4));
    // the sizes `ds64` has: of the data, and of other chunks by name
    let mut data_size = None;
    let mut table: Vec<([u8; 4], u64)> = Vec::new();
    let mut wave = Wave::default();
    let (mut fmt, mut data) = (None, None);
    let mut at = 12;
    let mut chunks = 0;
    while at < end {
        chunks += 1;
        if chunks > MAX_CHUNKS {
            return Err(too_many("chunks of the wave file", MAX_CHUNKS));
        }
        let (head, read) = bytes_at::<8>(file, at).map_err(&failed)?;
        if read < 8 {
            report.add(size(format!(
                "the last {read} bytes of the file are no chunk"
            )));
            break;
        }
        let name: [u8; 4] = head[..4].try_into().expect("four bytes");
        let mut said = u64::from(le32(&head, 4));
        if long && said == u64::from(u32::MAX) {
            let listed = table.iter().position(|(n, _)| *n == name);
            if let Some(size) = match name {
                _ if name == *b"data" => data_size,
                _ => listed.map(|i| table.swap_remove(i).1),
            } {
                said = size;
            }
        }
        let start = at + 8;
        let held = said.min(end - start);
        // the first of a kind is the one that is read
        let second = |slot: &mut Option<Place>| {
            let second = slot.is_some();
            slot.get_or_insert((start, held));
            second
        };
        let twice = match &name {
            b"ds64" if long && at != 12 => {
                report.add(Finding::new(
                    Rule::Syntax,
                    "wave",
                    format!("the ds64 chunk at byte {at} is not its first chunk"),
                ));
                false
            }
            b"ds64" if long && held < 28 => {
                report.add(size(format!(
                    "the ds64 chunk has {held} bytes, and its sizes take 28"
                )));
                false
            }
            b"ds64" if long => {
                let (ds64, _) = bytes_at::<28>(file, start).map_err(&failed)?;
                whole = le64(&ds64, 0);
                data_size = Some(le64(&ds64, 8));
                let (listed, room) = (u64::from(le32(&ds64, 24)), (held - 28) / 12);
                if listed > room {
                    report.add(size(format!(
                        "the ds64 chunk says {listed} sizes and has room for {room}"
                    )));
                }
                let entries = listed.min(room);
                if entries > MAX_CHUNKS as u64 {
                    return Err(too_many("sizes of the ds64 chunk", MAX_CHUNKS));
                }
                for i in 0..entries {
                    let (entry, _) = bytes_at::<12>(file, start + 28 + 12 * i).map_err(&failed)?;
                    table.push((entry[..4].try_into().expect("four bytes"), le64(&entry, 4)));
                }
                false
            }
            b"fmt " => second(&mut fmt),
            b"data" => second(&mut data),
            b"axml" => second(&mut wave.axml),
            b"chna" => second(&mut wave.chna),
            _ => false,
        };
        let shown = String::from_utf8_lossy(&name);
        if twice {
            report.add(Finding::new(
                Rule::Syntax,
                "wave",
                format!("it has a second {shown:?} chunk"),
            ));
        }
        if held < said {
            report.add(size(format!(
                "the {shown:?} chunk at byte {at} says {said} bytes, and the file has {held} for it"
            )));
            break;
        }
        at = start + said + said % 2;
    }
    // a pad byte at the end can be missing
    if whole.saturating_add(8).abs_diff(end) > 1 {
        report.add(size(format!(
            "its header says {} bytes, and the file has {end}",
            whole.saturating_add(8)
        )));
    }
    let Some((at, held @ 16..)) = fmt else {
        report.add(Finding::new(
            Rule::AudioFormat,
            "wave",
            "it has no fmt chunk of 16 bytes or more, which says its format",
        ));
        return Ok(wave);
    };
    let (fmt, _) = bytes_at::<40>(file, at).map_err(&failed)?;
    let channels = le16(&fmt, 2);
    let (rate, align, bits) = (le32(&fmt, 4), le16(&fmt, 12), le16(&fmt, 14));
    let mut code = le16(&fmt, 0);
    let mut used = bits;
    if code == 0xFFFE {
        // the extensible form: the bits that are used, and a GUID with the code
        // at its head
        let own = le16(&fmt, 16);
        if held < 40 || own < 22 || u64::from(own) + 18 > held {
            report.add(Finding::new(
                Rule::AudioFormat,
                "wave",
                format!(
                    "its fmt chunk is of the extensible form, which takes 40 bytes, 22 of them of the extension: it has {held}, and says {}",
                    if held < 18 { 0 } else { own }
                ),
            ));
            return Ok(wave);
        }
        if fmt[26..] != *b"\0\0\0\0\x10\0\x80\0\0\xAA\0\x38\x9B\x71" {
            return Err(unsupported(
                "the audio is of a sub-format that is neither PCM nor float",
            ));
        }
        code = le16(&fmt, 24);
        let valid = le16(&fmt, 18);
        if valid > bits {
            report.add(Finding::new(
                Rule::AudioFormat,
                "wave",
                format!("its fmt chunk says that {valid} of {bits} bits are used"),
            ));
        }
        used = Some(valid)
            .filter(|n| (1..bits).contains(n))
            .unwrap_or(bits);
    }
    if !matches!(code, 1 | 3) {
        return Err(unsupported(format!(
            "the audio is of the WAVE format {code}, and PCM (1) and float (3) are read"
        )));
    }
    if u32::from(channels) > MAX_CHANNELS {
        return Err(too_many("audio channels", MAX_CHANNELS));
    }
    wave.bits = Some(used);
    report.sample_rate = Some(rate);
    report.channels = Some(u32::from(channels));
    if rate == 0
        || align == 0
        || u32::from(align) != u32::from(channels) * u32::from(bits.div_ceil(8))
    {
        report.add(Finding::new(
            Rule::AudioFormat,
            "wave",
            format!(
                "its fmt chunk says code {code}, {rate} Hz and {align} bytes for {channels} channels of {bits} bits"
            ),
        ));
    } else if (code, bits, used, rate) != (1, 24, 24, 48_000) {
        report.add(Finding::new(
            Rule::AudioProfile,
            "wave",
            format!(
                "it holds {used}-bit {}{} at {rate} Hz; the Dolby Atmos master ADM profile has 24-bit integers at 48000 Hz",
                if code == 1 { "integers" } else { "floats" },
                if used == bits {
                    String::new()
                } else {
                    format!(" in {bits} bits")
                }
            ),
        ));
    }
    match data {
        Some((_, data)) if align > 0 => {
            report.frames = Some(data / u64::from(align));
            if !data.is_multiple_of(u64::from(align)) {
                report.add(size(format!(
                    "its {data} bytes of samples are no whole number of frames of {channels} channels"
                )));
            }
        }
        Some(_) => {}
        None => report.add(size("it has no data chunk".into())),
    }
    Ok(wave)
}
