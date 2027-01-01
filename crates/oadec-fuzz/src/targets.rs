//! The targets: one function per parser or decoder, each asserting what has
//! to hold of any input.

use oadec_eac3::{
    FrameHeader, MAX_PENDING_GROUPS, MAX_PROGRAM_CHANNELS, OnCrcError, Options, ProgramDecoder,
};

const CRC_POLICIES: [OnCrcError; 2] = [OnCrcError::Conceal, OnCrcError::Decode];
use oadec_emdf::container::{self, Container};
use oadec_emdf::joc::{Joc, SparseReading};
use oadec_emdf::oamd::Oamd;
use oadec_joc::{BANDS, Complex, JocDecoder, SteepReading};
use oadec_spatial::inspect::{
    self, CheckError, Class, Report, check_adm, check_damf, read_updates,
};
use oadec_truehd::{
    AccessUnit, Decoder, ExtractStats, Extractor, ParserState, SampleBuffer, Segment, StreamConfig,
    Unit,
};

pub use crate::parity::verdict_parity;

/// The most samples one access unit decodes to, at 192 kHz.
const MAX_SAMPLES_PER_UNIT: usize = 160;
/// Access units one input may put through the unit parser.
const MAX_UNITS: usize = 64;
/// The most channels a presentation has.
const MAX_CHANNELS: usize = 16;
/// Time slots of a frame of six blocks.
const SLOTS: usize = 24;
/// Frames one input may push through the programme decoder.
const MAX_FRAMES: usize = 64;

/// What the extractor makes of `data` handed over `chunk` bytes at a time:
/// the units, the trailing bytes when the stream ended without an error, and
/// the statistics.
fn extract(data: &[u8], chunk: usize) -> (Vec<Unit>, Option<u64>, ExtractStats) {
    let mut extractor = Extractor::new();
    let mut units = Vec::new();
    for piece in data.chunks(chunk.max(1)) {
        extractor.push(piece);
        loop {
            match extractor.next_unit() {
                Ok(Some(unit)) => units.push(unit),
                Ok(None) => break,
                Err(_) => return (units, None, extractor.stats),
            }
        }
    }
    match extractor.finish() {
        Ok((rest, trailing)) => {
            units.extend(rest);
            (units, Some(trailing), extractor.stats)
        }
        Err(_) => (units, None, extractor.stats),
    }
}

/// Framing access units out of a byte stream. The extractor is fed whatever a
/// file read or a pipe hands it, so what it makes of a stream must not depend
/// on where the reads fell; and every byte of the stream is in a unit, passed
/// over, or left at the end. The first byte of the input says how large the
/// reads are.
pub fn truehd_extract(data: &[u8]) {
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let whole = extract(stream, stream.len());
    let pieces = extract(stream, usize::from(first) + 1);
    assert!(whole == pieces, "the units depend on where the reads fall");
    if let (units, Some(trailing), stats) = &whole {
        let in_units: u64 = units.iter().map(|u| u.bytes.len() as u64).sum();
        assert_eq!(
            in_units + stats.skipped_bytes + trailing,
            stream.len() as u64,
            "a byte is neither in a unit, nor passed over, nor left at the end"
        );
        assert_eq!(stats.units, units.len() as u64);
    }
}

/// Access units one after another, the first with a major sync: each one's
/// header, major sync, directory and extra data, then every substream segment
/// down to the block data, with the state the units before it left. The two
/// ways of parsing a segment, with and without the place of a failure, are
/// one parser: they agree on the segment, on the failure and on the state
/// they leave. Nothing a unit says about itself may point outside it.
pub fn truehd_unit(data: &[u8]) {
    let mut config: Option<StreamConfig> = None;
    let mut parser: Option<ParserState> = None;
    let mut buf = Box::<SampleBuffer>::default();
    let mut rest = data;
    for _ in 0..MAX_UNITS {
        let Ok((unit, next)) = AccessUnit::parse(rest, config.as_ref()) else {
            return;
        };
        let len = unit.header.length_bytes();
        assert!(unit.segments_end() <= len && len <= rest.len());
        // as the stream scan keeps it: a major sync brings the state up to
        // its configuration, and a substream is read from its first restart
        // header on
        if unit.major_sync.is_some() || parser.is_none() {
            match &mut parser {
                Some(state) => state.update(&next),
                None => parser = Some(ParserState::new(&next)),
            }
        }
        if let Some(state) = parser.as_mut() {
            for (i, entry) in unit.directory.iter().enumerate().take(state.substreams) {
                let Some(bytes) = rest.get(unit.segment_range(i)) else {
                    continue;
                };
                if !state.substream[i].restart_seen && entry.restart_nonexistent {
                    continue;
                }
                let mut twin = state.clone();
                let plain = Segment::parse(bytes, &mut twin, i, entry.crc_present, &mut buf);
                let located = Segment::parse_located(bytes, state, i, entry.crc_present, &mut buf);
                match (plain, located) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(format!("{a:?}"), format!("{b:?}"));
                        assert!(a.len_bits <= bytes.len() * 8);
                    }
                    (Err(a), Err((b, bit))) => {
                        assert_eq!(a.to_string(), b.to_string());
                        assert!(bit <= bytes.len() * 8);
                        state.substream[i].restart_seen = false;
                        twin.substream[i].restart_seen = false;
                    }
                    _ => panic!("the located parse and the plain parse disagree"),
                }
                assert_eq!(
                    format!("{:?}", twin.substream[i]),
                    format!("{:?}", state.substream[i]),
                    "the two parses leave different states"
                );
            }
        }
        config = Some(next);
        rest = &rest[len..];
    }
}

/// [`truehd_unit`] on the input with its checksums put right first. A parser
/// stops at the CRC of a restart header that does not hold, and a changed
/// field under it is never read; with the CRC recomputed it is, and the block
/// and matrix syntax behind it with it. A repair that has been made leaves
/// nothing for a second one to do.
pub fn truehd_unit_repaired(data: &[u8]) {
    let mut stream = data.to_vec();
    oadec_truehd::repair_stream(&mut stream);
    let once = stream.clone();
    let (again, _) = oadec_truehd::repair_stream(&mut stream);
    assert!(
        !again.any() && stream == once,
        "a second repair changed something: {again:?}"
    );
    truehd_unit(&stream);
}

fn units_of(stream: &[u8]) -> Vec<Unit> {
    let mut extractor = Extractor::new();
    extractor.push(stream);
    let mut out = Vec::new();
    while let Ok(Some(unit)) = extractor.next_unit() {
        out.push(unit);
    }
    if let Ok((rest, _)) = extractor.finish() {
        out.extend(rest);
    }
    out
}

/// Decodes `units` at `presentation`, damage concealed; a digest of every
/// sample made.
fn decode_units(units: &[Unit], presentation: usize) -> u64 {
    let mut decoder: Option<Decoder> = None;
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    for unit in units {
        if decoder.is_none() {
            let Ok((parsed, _)) = AccessUnit::parse(&unit.bytes, None) else {
                continue;
            };
            let Some(sync) = &parsed.major_sync else {
                continue;
            };
            decoder = Decoder::new(sync, presentation).ok();
        }
        let Some(running) = decoder.as_mut() else {
            continue;
        };
        match running.decode_concealing(&unit.bytes) {
            Ok((decoded, _)) => {
                assert!(decoded.pcm.len() <= MAX_SAMPLES_PER_UNIT);
                assert!(decoded.channels <= MAX_CHANNELS);
                for row in decoded.pcm {
                    for &sample in &row[..decoded.channels] {
                        digest = (digest ^ u64::from(sample as u32)).wrapping_mul(0x0100_0000_01b3);
                    }
                }
            }
            // a stream that changes its layout ends the decode; what follows
            // starts again at the next major sync
            Err(_) => decoder = None,
        }
    }
    digest
}

/// A whole TrueHD or MLP stream through the decoder, damage concealed.
/// Whatever the stream holds, a unit decodes to no more than the samples and
/// channels the format allows, and decoding the same bytes twice gives the
/// same samples: a decoder carries no state it did not get from the stream.
/// The first byte of the input picks the presentation.
pub fn truehd_decode(data: &[u8]) {
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let presentation = usize::from(first % 4);
    let units = units_of(stream);
    assert_eq!(
        decode_units(&units, presentation),
        decode_units(&units, presentation),
        "two decodes of the same bytes differ"
    );
}

/// [`truehd_decode`] on the input with its checksums put right first. The
/// decoder writes silence for a segment that fails its parity or its CRC, so
/// a changed sample or coefficient reaches the arithmetic only once those
/// hold again.
pub fn truehd_decode_repaired(data: &[u8]) {
    let mut input = data.to_vec();
    if let Some((_, stream)) = input.split_first_mut() {
        oadec_truehd::repair_stream(stream);
    }
    truehd_decode(&input);
}

fn check_container(container: &Container, bytes: &[u8]) {
    assert!(container.len_bits <= bytes.len() * 8);
    for payload in &container.payloads {
        assert!(payload.data_bit + payload.data.len() * 8 <= bytes.len() * 8);
        // the payloads this decoder reads are parsed as the pipeline would
        match payload.id {
            container::PAYLOAD_ID_OAMD => drop(Oamd::parse(&payload.data)),
            container::PAYLOAD_ID_JOC => {
                drop(Joc::parse(&payload.data, SparseReading::AsPrinted));
                drop(Joc::parse(&payload.data, SparseReading::Measured));
            }
            _ => {}
        }
    }
}

/// An EMDF container in both its carriages: the Evolution frame of a TrueHD
/// access unit and the container behind its sync word in an E-AC-3 skip
/// field. A container that opens says where each payload is and how long it
/// was, and neither may reach past the bytes it was read from.
pub fn emdf_container(data: &[u8]) {
    if let Ok(container) = container::parse_evolution(data) {
        check_container(&container, data);
    }
    if let Ok((container, declared)) = container::parse_emdf_with_sync(data) {
        // the sync word and the length come before the bytes the length declares
        assert!(4 + declared <= data.len());
        check_container(&container, data);
    }
    // The walk every command makes over the skip fields of a frame: it ends,
    // it goes forward, and a container it hands out is whole in the bytes it
    // was found in and is the one a parse from that place gives.
    let mut after = 0;
    for (at, candidate) in container::candidates(data) {
        assert!(at >= after, "the walk went back from {after} to {at}");
        assert_eq!(
            data[at..at + 2],
            container::EMDF_SYNCWORD.to_be_bytes(),
            "{at}"
        );
        after = at + 1;
        if let Ok((container, declared)) = candidate {
            assert!(at + 4 + declared <= data.len());
            check_container(&container, &data[at..]);
            // what it steps over holds no place it hands out again
            after = at + declared.max(4);
        }
    }
}

/// An object audio metadata payload. A payload that parses answers everything
/// the writers later ask of it, and describes no more than its bytes can
/// hold: a field that claims a million entries for a hundred bytes shows in
/// the size of what was built from it.
pub fn oamd_parse(data: &[u8]) {
    let Ok(oamd) = Oamd::parse(data) else {
        return;
    };
    let _ = oamd.gain_and_size_counts();
    let _ = oamd.object_element();
    let _ = oamd.extended_object_element();
    let _ = oamd.trim_element();
    assert!(
        format!("{oamd:?}").len() < (data.len() + 64) * 4096,
        "a payload of {} bytes describes far more than it holds",
        data.len()
    );
}

/// A JOC payload, parsed under both readings of the sparse mode and then put
/// through the reconstruction: side information that parses must give
/// matrices the decoder can interpolate and apply, with every number finite.
pub fn joc_params(data: &[u8]) {
    for reading in [SparseReading::AsPrinted, SparseReading::Measured] {
        let Ok(joc) = Joc::parse(data, reading) else {
            continue;
        };
        assert!(joc.bits_used <= data.len() * 8 + 7);
        assert!(joc.clipgain.is_finite());
        assert_eq!(joc.objects.len(), joc.num_objects);
        for steep in [SteepReading::Measured, SteepReading::AsPrinted] {
            let mut decoder = JocDecoder::new(joc.num_channels, joc.num_objects);
            decoder.set_steep_reading(steep);
            decoder.update(&joc, SLOTS);
            let input = vec![[Complex { re: 1.0, im: -1.0 }; BANDS]; joc.num_channels];
            let mut output = vec![[Complex::default(); BANDS]; joc.num_objects];
            for slot in 0..SLOTS {
                decoder.reconstruct(slot, &input, &mut output);
                for object in &output {
                    for band in object {
                        assert!(band.re.is_finite() && band.im.is_finite());
                    }
                }
            }
            // a frame with no payload holds the matrices it has
            decoder.hold(SLOTS);
            decoder.reconstruct(0, &input, &mut output);
        }
    }
}

/// The samples a fresh core decoder makes of `frame`, as their bit patterns;
/// none when the frame does not decode.
fn decode_frame(frame: &[u8], options: Options, crc: OnCrcError) -> Vec<Vec<u32>> {
    let mut decoder = oadec_eac3::Decoder::new(options);
    decoder.set_on_crc_error(crc);
    let mut out = Vec::new();
    let mut take = |pcm: Vec<Vec<f32>>| {
        for channel in pcm {
            assert!(
                channel.iter().all(|s| s.is_finite()),
                "a sample is not finite"
            );
            out.push(channel.iter().map(|s| s.to_bits()).collect());
        }
    };
    if let Ok(Some(decoded)) = decoder.decode(frame) {
        take(decoded.pcm);
    }
    // a frame with enhanced coupling is held until the next one or the end
    while let Ok(Some(decoded)) = decoder.flush() {
        take(decoded.pcm);
    }
    out
}

/// One AC-3 or E-AC-3 syncframe through the core decoder, dither off so that
/// the output is a function of the frame alone. A frame that decodes gives
/// finite samples, the same ones every time, under either reading of
/// enhanced coupling.
pub fn eac3_frame(data: &[u8]) {
    use oadec_eac3::{Frame, Noise};

    let Ok(header) = FrameHeader::parse(data) else {
        return;
    };
    let inspected = Frame::inspect(data, &mut Noise::default());
    let decoded = Frame::parse(
        data,
        &mut Noise::default(),
        Options {
            dither: false,
            ..Options::default()
        },
    );
    match (inspected, decoded) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.header, b.header);
            assert_eq!(a.bsi, b.bsi);
            assert_eq!(a.skip_fields, b.skip_fields);
            assert_eq!(a.skip_bits, b.skip_bits);
            assert_eq!(a.skipflde_bit, b.skipflde_bit);
            assert_eq!(a.coverage, b.coverage);
            assert_eq!(a.end_bit, b.end_bit);
            assert_eq!(a.crc_ok, b.crc_ok);
            assert_eq!(a.transproc, b.transproc);
            assert_eq!(a.tail_overrun, b.tail_overrun);
            assert_eq!(a.auxdata, b.auxdata);
            assert_eq!(a.auxdata_overrun, b.auxdata_overrun);
            assert_eq!(a.breaches, b.breaches);
            assert_eq!(a.blocks.len(), b.blocks.len());
            for (a, b) in a.blocks.iter().zip(&b.blocks) {
                assert_eq!(a.blksw, b.blksw);
                assert_eq!(a.coupling, b.coupling);
                assert_eq!(a.coeffs.len(), b.coeffs.len());
            }
        }
        (Err(a), Err(b)) => assert_eq!(a, b),
        (a, b) => panic!(
            "inspection and full parsing disagree: {:?} / {:?}",
            a.err(),
            b.err()
        ),
    }
    let Some(frame) = data.get(..header.frame_bytes) else {
        return;
    };
    for ecpl_full in [false, true] {
        let options = Options {
            dither: false,
            tpnp: true,
            ecpl_full,
            block_info: true,
            samples: true,
        };
        for crc in CRC_POLICIES {
            assert!(
                decode_frame(frame, options, crc) == decode_frame(frame, options, crc),
                "two decodes of the same frame differ"
            );
        }
    }
}

/// Takes the groups that are ready out of a programme decoder and out of one
/// that was pushed the same frames and makes no samples. The second hands out
/// a group where the first does and no other, the same group but for its
/// samples.
fn drain(decoder: &mut ProgramDecoder, unheard: &mut ProgramDecoder) {
    loop {
        let (frame, twin) = match (decoder.pop(), unheard.pop()) {
            (None, None) => return,
            (Some(frame), Some(twin)) => (frame, twin),
            (a, b) => panic!(
                "one programme handed out a group and the other none: {} and {}",
                a.is_some(),
                b.is_some()
            ),
        };
        let channels = frame.channels();
        assert!(channels <= MAX_PROGRAM_CHANNELS);
        let samples = frame.samples();
        for i in 0..channels {
            assert_eq!(frame.channel(i).len(), samples);
        }
        assert_eq!(twin.index, frame.index);
        assert_eq!(twin.layout, frame.layout);
        assert_eq!(twin.layout_changed, frame.layout_changed);
        assert_eq!(twin.parts.len(), frame.parts.len());
        for (b, a) in twin.parts.iter().zip(&frame.parts) {
            assert_eq!(b.key, a.key);
            assert_eq!(b.locations, a.locations);
            assert_eq!(b.lfe_implied, a.lfe_implied);
            let (b, a) = (&b.decoded, &a.decoded);
            assert_eq!(b.header, a.header);
            assert_eq!(b.bsi, a.bsi);
            assert_eq!(b.skip_fields, a.skip_fields);
            assert_eq!(b.auxdata, a.auxdata);
            assert_eq!(b.auxdata_overrun, a.auxdata_overrun);
            assert_eq!(b.coverage, a.coverage);
            assert_eq!(b.crc_ok, a.crc_ok);
            assert_eq!(b.used_bits, a.used_bits);
            assert_eq!(b.transproc, a.transproc);
            assert_eq!(b.tail_overrun, a.tail_overrun);
            assert_eq!(b.pcm.len(), a.pcm.len());
            assert!(b.pcm.iter().all(Vec::is_empty), "samples nobody asked for");
        }
    }
}

/// A run of syncframes through the programme decoder, which sorts independent
/// and dependent substreams into frame groups. Whatever order the frames come
/// in, and whatever is missing or repeated, the decoder keeps a bounded
/// number of groups waiting and every group it hands out has the channels of
/// its layout, all of one length. And a decoder that makes no samples, which
/// is what reads a stream without listening to it, makes of the same frames
/// what the one that makes them does: the same groups in the same calls, and
/// the same counts.
pub fn eac3_program(data: &[u8]) {
    for crc in CRC_POLICIES {
        eac3_program_with(data, crc);
    }
}

fn eac3_program_with(data: &[u8], crc: OnCrcError) {
    let options = Options {
        dither: false,
        tpnp: true,
        ecpl_full: false,
        // the tools that print or rewrite a frame make the record of every
        // block from whatever they are given: it stays under the fuzzer
        block_info: true,
        samples: true,
    };
    let mut decoder = ProgramDecoder::new(options).with_crc_policy(crc);
    let mut unheard = ProgramDecoder::new(Options {
        samples: false,
        block_info: false,
        ..options
    })
    .with_crc_policy(crc);
    let mut at = 0;
    let mut pushed = 0;
    while at + 8 <= data.len() && pushed < MAX_FRAMES {
        let Ok(header) = FrameHeader::parse(&data[at..]) else {
            at += 1;
            continue;
        };
        let Some(frame) = data.get(at..at + header.frame_bytes) else {
            break;
        };
        // a frame the core cannot read is the caller's to count; the
        // programme goes on with the next
        let took = decoder.push(frame, &header);
        let twin = unheard.push(frame, &header);
        assert_eq!(
            took.map_err(|e| e.to_string()),
            twin.map_err(|e| e.to_string())
        );
        drain(&mut decoder, &mut unheard);
        at += header.frame_bytes.max(1);
        pushed += 1;
    }
    let ended = decoder.finish();
    let twin = unheard.finish();
    assert_eq!(
        ended.map_err(|e| e.to_string()),
        twin.map_err(|e| e.to_string())
    );
    drain(&mut decoder, &mut unheard);
    assert!(decoder.stats().max_pending_groups <= MAX_PENDING_GROUPS);
    assert_eq!(
        format!("{:?}", unheard.stats()),
        format!("{:?}", decoder.stats())
    );
}

/// What one presentation came to in an access unit: a digest of its samples
/// with what the decoder said of them, the presentation gone, or the error
/// that ended its decode.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Came {
    Samples {
        digest: u64,
        channels: usize,
        duplicate: bool,
        concealed: bool,
        output_delta: Option<u16>,
        fault: Option<String>,
    },
    Gone,
    Failed(String),
}

impl Came {
    fn samples(d: &oadec_truehd::Decoded<'_>, fault: Option<String>) -> Self {
        assert!(d.pcm.len() <= MAX_SAMPLES_PER_UNIT);
        assert!(d.channels <= MAX_CHANNELS);
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for row in d.pcm {
            for &sample in &row[..d.channels] {
                digest = (digest ^ u64::from(sample as u32)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        Self::Samples {
            digest,
            channels: d.channels,
            duplicate: d.duplicate,
            concealed: d.concealed,
            output_delta: d.output_delta,
            fault,
        }
    }
}

/// The units of `stream` from its first major sync, at most [`MAX_UNITS`],
/// and that major sync.
fn units_from_sync(stream: &[u8]) -> Option<(Vec<Unit>, oadec_truehd::MajorSync)> {
    let units = units_of(stream);
    let start = units.iter().position(|u| u.has_major_sync)?;
    let units: Vec<Unit> = units.into_iter().skip(start).take(MAX_UNITS).collect();
    let (first, _) = AccessUnit::parse(&units.first()?.bytes, None).ok()?;
    Some((units, first.major_sync?))
}

/// A TrueHD or MLP stream decoded at every presentation it carries in one
/// pass, against a decoder of each presentation alone: unit for unit the same
/// samples, flags, faults, presentations gone and errors, and at the end the
/// same counters; concealing, and strict, where a decode of its own stops at
/// its first fault and the one pass goes on with the others. A change of one
/// presentation's channels that a decoder of it alone stops at stops that one
/// alone in the pass too, concealing or strict. The first byte
/// of the input says whether a change of configuration is followed.
pub fn truehd_multi(data: &[u8]) {
    use oadec_truehd::{MultiDecoder, OnConfigChange, PresentationOut, Strict};
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let policy = if first & 1 == 0 {
        OnConfigChange::Stop
    } else {
        OnConfigChange::Continue
    };
    let Some((units, sync)) = units_from_sync(stream) else {
        return;
    };
    let carried: Vec<usize> = (0..4).filter(|&p| Decoder::new(&sync, p).is_ok()).collect();
    if carried.is_empty() {
        return;
    }
    for strict in [false, true] {
        let Ok(mut multi) = MultiDecoder::new(&sync, &carried) else {
            panic!("a presentation each decoder takes, the one pass refuses");
        };
        multi.on_config_change(policy);
        let mut together: Vec<Vec<Came>> = vec![Vec::new(); 4];
        let mut stopped = [false; 4];
        for unit in &units {
            let came: Vec<(usize, Came)> = if strict {
                match multi.decode(&unit.bytes) {
                    Ok(d) => carried
                        .iter()
                        .map(|&p| {
                            let came = match d.presentation(p) {
                                Some(Strict::Samples(s)) => Came::samples(&s, None),
                                Some(Strict::Fault(e)) => Came::Failed(e.to_string()),
                                Some(Strict::Gone) => Came::Gone,
                                None => panic!("a selected presentation came to nothing"),
                            };
                            (p, came)
                        })
                        .collect(),
                    Err(e) => carried
                        .iter()
                        .map(|&p| (p, Came::Failed(e.to_string())))
                        .collect(),
                }
            } else {
                match multi.decode_concealing(&unit.bytes) {
                    Ok(d) => carried
                        .iter()
                        .map(|&p| {
                            let came = match d.presentation(p) {
                                Some(PresentationOut::Available { decoded, fault }) => {
                                    Came::samples(&decoded, fault.map(ToString::to_string))
                                }
                                Some(PresentationOut::Gone) => Came::Gone,
                                // a change of its channels stopped this one
                                // alone, as it stops a decoder of it alone
                                None => match d.stopped(p) {
                                    Some(e) => Came::Failed(e.to_string()),
                                    None => {
                                        panic!("a selected presentation came to nothing")
                                    }
                                },
                            };
                            (p, came)
                        })
                        .collect(),
                    Err(e) => carried
                        .iter()
                        .map(|&p| (p, Came::Failed(e.to_string())))
                        .collect(),
                }
            };
            for (p, came) in came {
                if stopped[p] {
                    continue;
                }
                stopped[p] = matches!(came, Came::Failed(_));
                together[p].push(came);
            }
            if carried.iter().all(|&p| stopped[p]) {
                break;
            }
        }
        for &p in &carried {
            let Ok(mut alone) = Decoder::new(&sync, p) else {
                unreachable!("carried above");
            };
            alone.on_config_change(policy);
            let mut own = Vec::new();
            for unit in &units {
                let came = if strict {
                    match alone.decode(&unit.bytes) {
                        Ok(d) => Came::samples(&d, None),
                        Err(oadec_truehd::Error::PresentationGone { .. }) => Came::Gone,
                        Err(e) => Came::Failed(e.to_string()),
                    }
                } else {
                    match alone.decode_concealing(&unit.bytes) {
                        Ok((d, fault)) => Came::samples(&d, fault.map(|e| e.to_string())),
                        Err(oadec_truehd::Error::PresentationGone { .. }) => Came::Gone,
                        Err(e) => Came::Failed(e.to_string()),
                    }
                };
                let failed = matches!(came, Came::Failed(_));
                own.push(came);
                if failed {
                    break;
                }
            }
            assert_eq!(
                together[p], own,
                "presentation {p}, strict {strict}: the one pass differs from its own decoder"
            );
            if !stopped[p] {
                assert_eq!(
                    multi.stats(p).map(|s| format!("{s:?}")),
                    Some(format!("{:?}", alone.stats())),
                    "presentation {p}, strict {strict}: the counters differ"
                );
            }
        }
    }
}

/// What a decoder of presentation `p` came to over `units`, given sections
/// of at most `cut` units from each major sync it comes to without one: what
/// each unit came to, up to the first failure, and the counters and the
/// timing at the end.
fn from_sections(
    units: &[Unit],
    sync: &oadec_truehd::MajorSync,
    p: usize,
    policy: oadec_truehd::OnConfigChange,
    strict: bool,
    cut: Option<usize>,
) -> (Vec<Came>, String) {
    let Ok(mut decoder) = Decoder::new(sync, p) else {
        unreachable!("a presentation the stream carries");
    };
    decoder.on_config_change(policy);
    let mut came = Vec::new();
    for (k, unit) in units.iter().enumerate() {
        if let Some(cut) = cut
            && unit.has_major_sync
            && decoder.wants_section()
        {
            let run = &units[k..(k + cut).min(units.len())];
            let spent = decoder.spent();
            if let Some(section) = oadec_truehd::Section::decode(run.into(), p, spent) {
                decoder.give(section);
            }
        }
        let one = if strict {
            match decoder.decode(&unit.bytes) {
                Ok(d) => Came::samples(&d, None),
                Err(oadec_truehd::Error::PresentationGone { .. }) => Came::Gone,
                Err(e) => Came::Failed(e.to_string()),
            }
        } else {
            match decoder.decode_following(&unit.bytes) {
                Ok(f) => Came::samples(&f.decoded, f.fault.map(|e| e.to_string())),
                Err(oadec_truehd::Error::PresentationGone { .. }) => Came::Gone,
                Err(e) => Came::Failed(e.to_string()),
            }
        };
        // a strict decoder goes on past a fault, and its state after one is
        // held to be the same too
        let failed = matches!(one, Came::Failed(_));
        came.push(one);
        if failed && !strict {
            break;
        }
    }
    let end = format!("{:?}\n{:?}", decoder.stats(), decoder.timing());
    (came, end)
}

/// Units of the stream [`truehd_threads`] decodes on threads: some runs of
/// them, which are 128 units at least.
const THREADED_UNITS: usize = 600;

/// A TrueHD or MLP stream decoded on one thread and on more.
///
/// By a decoder given sections of the units to come, as the threads of a
/// decode give them, against one given none: at every presentation,
/// concealing and strict, unit for unit the same samples, flags, faults and
/// errors, and at the end the same counters and timing. And by a decode of
/// the stream as it arrives, on one thread and on three, the units laid end
/// to end until they make runs: the same events, samples and verdict. The
/// first byte of the input says whether a change of configuration is
/// followed, and how long a section is.
pub fn truehd_threads(data: &[u8]) {
    use oadec_engine::stream::{LayoutChange, StreamOptions};
    use oadec_truehd::OnConfigChange;
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let follow = first & 1 == 1;
    let policy = if follow {
        OnConfigChange::Continue
    } else {
        OnConfigChange::Stop
    };
    let cut = 1 + usize::from(first >> 1) % MAX_UNITS;
    let Some((units, sync)) = units_from_sync(stream) else {
        return;
    };
    let carried: Vec<usize> = (0..4).filter(|&p| Decoder::new(&sync, p).is_ok()).collect();
    for strict in [false, true] {
        for &p in &carried {
            let one = from_sections(&units, &sync, p, policy, strict, None);
            let more = from_sections(&units, &sync, p, policy, strict, Some(cut));
            assert_eq!(
                one, more,
                "presentation {p}, strict {strict}: sections of {cut} units differ from none"
            );
        }
    }
    let Some(&widest) = carried.last() else {
        return;
    };
    let long: Vec<u8> = units
        .iter()
        .cycle()
        .take(THREADED_UNITS)
        .flat_map(|unit| unit.bytes.iter().copied())
        .collect();
    let on = |threads: usize| {
        let mut options = StreamOptions::new("<fuzz>");
        options.pcm.presentation = Some(widest);
        options.pcm.threads = Some(threads);
        if follow {
            options.on_layout_change = Some(LayoutChange::Split);
        }
        pushed_as(options, &long, || 1 << 16)
    };
    assert!(
        on(1) == on(3),
        "presentation {widest}: three threads differ from one"
    );
}

/// The bits of a major sync, from its `format_info` to its channel meaning,
/// that [`truehd_threads_repaired`] turns, by their place in the unit.
const SYNC_FIELDS: std::ops::Range<usize> = 8 * 8..30 * 8;

/// [`truehd_threads`] on the input with a field of its major syncs changed
/// and its checksums put right. A section is made of a run that opens with a
/// major sync, and one with a changed field is dropped with its unit while
/// its CRC says so: only with the CRC right is there a section under a
/// layout no encoder writes. A change anywhere in a stream seldom meets one
/// of those fields, and what it does shows where the major syncs of a stream
/// do not agree. So the first two bytes of the input name the bit to turn
/// and the major syncs to turn it in (every one, the first, or all the
/// others), the rest is an input of [`truehd_threads`], and its units are
/// laid end to end three times before the bit is turned.
pub fn truehd_threads_repaired(data: &[u8]) {
    let Some((&[bit, which, how], stream)) = data.split_first_chunk() else {
        return;
    };
    let mut ends = Vec::new();
    let mut at = 0;
    while let Some(unit) = stream.get(at..) {
        let len = oadec_truehd::AuHeader::parse(unit).map_or(0, |header| header.length_bytes());
        if len < 4 || len > unit.len() || ends.len() == MAX_UNITS {
            break;
        }
        at += len;
        ends.push(at);
    }
    let mut long = stream[..at].repeat(3);
    // a bit past the fields is none: the input as it is, repaired
    let bit = SYNC_FIELDS.start + usize::from(bit);
    let mut syncs = 0;
    for start in (0..3).flat_map(|k| {
        let starts = std::iter::once(0).chain(ends.iter().copied());
        starts.take(ends.len()).map(move |start| k * at + start)
    }) {
        let unit = &mut long[start..];
        if unit.len() <= SYNC_FIELDS.end / 8
            || oadec_truehd::MajorSync::pattern_at(&unit[4..]).is_none()
        {
            continue;
        }
        let turned = match which % 3 {
            0 => true,
            1 => syncs == 0,
            _ => syncs > 0,
        };
        if turned && SYNC_FIELDS.contains(&bit) {
            unit[bit / 8] ^= 0x80 >> (bit % 8);
        }
        syncs += 1;
    }
    oadec_truehd::repair_stream(&mut long);
    truehd_threads(&[&[how][..], &long].concat());
}

/// What a stream decoder told, in order: its events, and its samples by
/// unit.
#[derive(Debug, Default, PartialEq)]
struct Told {
    events: Vec<String>,
    pcm: Vec<(u64, u64)>,
}

impl oadec_engine::stream::StreamSink for Told {
    fn event(
        &mut self,
        event: &oadec_engine::stream::StreamEvent,
    ) -> oadec_engine::stream::SinkResult {
        self.events.push(format!("{event:?}"));
        Ok(())
    }

    fn pcm(
        &mut self,
        frame: oadec_engine::stream::PcmFrame<'_>,
    ) -> oadec_engine::stream::SinkResult {
        self.pcm
            .push((frame.unit, crate::seeds::fnv1a(frame.bytes)));
        Ok(())
    }
}

/// Pushes `stream` in pieces whose lengths `cut` gives, and finishes.
fn pushed(
    stream: &[u8],
    crc: Option<OnCrcError>,
    cut: impl FnMut() -> usize,
) -> (Told, Result<String, String>) {
    let mut options = oadec_engine::stream::StreamOptions::new("<fuzz>");
    options.pcm.on_crc_error = crc;
    pushed_as(options, stream, cut)
}

/// [`pushed`], decoded as `options` ask.
fn pushed_as(
    options: oadec_engine::stream::StreamOptions,
    stream: &[u8],
    mut cut: impl FnMut() -> usize,
) -> (Told, Result<String, String>) {
    use oadec_engine::stream::StreamDecoder;
    let mut told = Told::default();
    let mut decoder = StreamDecoder::new(options);
    let mut at = 0;
    while at < stream.len() {
        let end = (at + cut().max(1)).min(stream.len());
        if let Err(e) = decoder.push(&stream[at..end], &mut told) {
            // a decode that ended with an error takes nothing more, and
            // says so, whatever is asked of it
            let again = decoder.push(&stream[at..end], &mut told);
            assert!(again.is_err(), "a push after an error was taken");
            assert!(decoder.flush(&mut told).is_err(), "a flush after an error");
            assert!(
                decoder.finish(&mut told).is_err(),
                "a finish after an error"
            );
            return (told, Err(format!("{e:#}")));
        }
        at = end;
    }
    let end = decoder
        .finish(&mut told)
        .map(|end| {
            format!(
                "{:?} {} {} {}",
                end.verdict(),
                end.samples,
                end.units,
                end.bytes
            )
        })
        .map_err(|e| format!("{e:#}"));
    (told, end)
}

/// `stream` with the headers of some of its AC-3 and E-AC-3 syncframes
/// changed, as `seed` says: what a decode that conceals tells apart from
/// bytes that are no frame. A stream of no such frames comes back as it is.
fn headers_damaged(stream: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = crate::mutate::Rng::new(seed);
    let mut out = stream.to_vec();
    let mut at = 0;
    while let Some(size) = stream
        .get(at..)
        .and_then(|rest| FrameHeader::parse(rest).ok())
        .map(|header| header.frame_bytes)
        .filter(|&size| size >= 8 && at + size <= stream.len())
    {
        let frame = &mut out[at..at + size];
        match rng.below(12) {
            // one bit of what the framer goes by, or a size at its largest
            0..=2 => frame[rng.below(6)] ^= 1 << rng.below(8),
            3 => {
                frame[2] |= 7;
                frame[3] = 0xFF;
            }
            4 => frame[..8].fill(0),
            // no body to know the frame by either
            5 => frame.fill(rng.below(256) as u8),
            _ => {}
        }
        at += size;
    }
    out
}

/// A stream of either family decoded as it arrives, in pieces of the lengths
/// the first byte of the input seeds, against the same bytes pushed whole:
/// the same events, samples and verdict, or the same error; and after an
/// error every call is an error, and none panics. So with the headers of
/// some of its syncframes damaged.
pub fn stream_push(data: &[u8]) {
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let stream = &stream[..stream.len().min(MAX_UNITS * 4096)];
    let damaged = headers_damaged(stream, u64::from(first));
    for (stream, crc) in [
        (stream, None),
        (stream, Some(OnCrcError::Decode)),
        (&damaged, None),
    ] {
        let whole = pushed(stream, crc, || usize::MAX);
        let mut rng = crate::mutate::Rng::new(u64::from(first));
        let most = 1 + usize::from(first) * 37;
        let pieces = pushed(stream, crc, || rng.below(most) + 1);
        assert!(pieces == whole, "the pieces differ from the whole");
    }
}

/// A reader that gives its bytes in reads of the lengths `next` says.
struct Cut<'a, F> {
    bytes: &'a [u8],
    at: usize,
    next: F,
}

impl<F: FnMut() -> usize> std::io::Read for Cut<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.bytes.len() - self.at;
        let n = (self.next)().max(1).min(buf.len()).min(left);
        buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A stage that writes down everything it is told.
#[derive(Default)]
struct PassTold(Vec<String>);

impl oadec_engine::pipeline::Stage for PassTold {
    fn unit(&mut self, unit: &oadec_engine::pipeline::UnitRef<'_>) -> anyhow::Result<()> {
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for &b in unit.bytes {
            digest = (digest ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0.push(format!(
            "{} {} {} {digest:016x} {:?} {:?}",
            unit.index,
            unit.offset,
            unit.bytes.len(),
            unit.truehd()
                .map(|u| (u.has_major_sync, u.resynced, u.gap_before)),
            unit.ac3().map(|h| h.frame_bytes),
        ));
        Ok(())
    }

    fn gap(&mut self, gap: &oadec_engine::pipeline::Ac3Gap) {
        self.0.push(format!("{gap:?}"));
    }

    fn lost(&mut self, frame: &oadec_engine::pipeline::LostFrame<'_>) -> anyhow::Result<()> {
        assert_eq!(frame.bytes.len(), frame.header.frame_bytes);
        self.0.push(format!("{frame:?}"));
        Ok(())
    }

    fn finish(&mut self, end: &oadec_engine::pipeline::PassEnd) -> anyhow::Result<()> {
        self.0.push(format!("{end:?}"));
        Ok(())
    }
}

/// What the stages of a pass, one that conceals if `conceals`, are told of
/// `stream` read in reads of the lengths `next` says: every unit, every gap
/// and the end, or the error.
fn pass_told(
    stream: &[u8],
    conceals: bool,
    next: impl FnMut() -> usize,
) -> Result<Vec<String>, String> {
    use oadec_engine::pipeline::{Once, Pass};
    let reader = Cut {
        bytes: stream,
        at: 0,
        next,
    };
    let once = Once::new(reader)
        .map_err(|e| e.to_string())?
        .concealing(conceals);
    let mut stage = PassTold::default();
    Pass::run(once, "fuzz", None, &mut [&mut stage]).map_err(|e| format!("{e:#}"))?;
    Ok(stage.0)
}

/// A stream of either family read once and told to the stages of a pass, in
/// reads of the lengths the first byte of the input seeds, against the same
/// bytes given in reads as long as the pass asks for: the same units, gaps
/// and end, or the same error. A pipe cuts its reads where it likes, and a
/// report must not depend on where. So where the headers of some syncframes
/// are damaged and the pass conceals them.
pub fn pipeline_push(data: &[u8]) {
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let stream = &stream[..stream.len().min(MAX_UNITS * 4096)];
    let damaged = headers_damaged(stream, u64::from(first));
    let most = 1 + usize::from(first) * 37;
    for (stream, conceals) in [(stream, false), (stream, true), (&damaged, true)] {
        let whole = pass_told(stream, conceals, || usize::MAX);
        let mut rng = crate::mutate::Rng::new(u64::from(first));
        let pieces = pass_told(stream, conceals, || rng.below(most) + 1);
        assert!(pieces == whole, "the pieces differ from the whole");
    }
    object_reader(stream, most);
    object_reader(&damaged, most);
}

/// Borrowed object events and their PCM must be independent of read boundaries,
/// with the channels before the first objects and without them. One seed has
/// channels before its objects ([`crate::seeds::Seeds::add_leading_channels`]);
/// a frame of 5.1 is put before the others too.
fn object_reader(stream: &[u8], small: usize) {
    const FIVE: &[u8] =
        include_bytes!("../../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3");
    let behind_channels = [&FIVE[..FIVE.len() / 12], stream].concat();
    for (stream, leading) in [(stream, false), (stream, true), (&behind_channels, true)] {
        object_events(stream, small, leading);
    }
}

fn object_events(stream: &[u8], small: usize, leading: bool) {
    use std::hash::{DefaultHasher, Hash, Hasher};

    use oadec_engine::object_stream::{
        ObjectEvent, ObjectSink, ObjectStreamOptions, SinkResult, decode_object_reader,
    };

    #[derive(Default)]
    struct Digest {
        hash: DefaultHasher,
        samples: u64,
    }

    impl ObjectSink for Digest {
        fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
            if let ObjectEvent::Pcm(block) = event {
                assert_eq!(block.first_sample, self.samples);
                assert_eq!(block.frames * block.columns, block.pcm.len());
                self.samples += block.frames as u64;
                (block.unit, block.frames, block.columns, block.pcm).hash(&mut self.hash);
            } else {
                format!("{event:?}").hash(&mut self.hash);
            }
            Ok(())
        }
    }

    let run = |size| {
        let reader = Cut {
            bytes: stream,
            at: 0,
            next: || size,
        };
        let mut options = ObjectStreamOptions::default();
        options.leading_channels = leading;
        let mut out = Digest::default();
        let end = decode_object_reader(reader, &options, &mut out);
        (out.hash.finish(), format!("{end:?}"))
    };
    assert_eq!(run(4 << 20), run(small));
}

/// Records given to a spool come back whole and in the order they were
/// given, whether the limit the first byte of the input sets kept them in
/// memory or sent them to a file; and the spool never holds more in memory
/// than its limit. The records are the input cut at every byte 0xFF.
pub fn spool_merge(data: &[u8]) {
    let Some((&first, rest)) = data.split_first() else {
        return;
    };
    // 64 bytes to 16 KiB: a short input stays in memory, a seed spills
    let limit = 64 + usize::from(first) * 64;
    let records: Vec<&[u8]> = rest.split(|&b| b == 0xFF).take(4096).collect();
    let mut spool = oadec_engine::spool::Spool::new(limit);
    for record in &records {
        spool.push(record).expect("a record is taken");
        assert!(spool.in_memory() <= limit, "more in memory than the limit");
    }
    assert_eq!(spool.records(), records.len() as u64);
    let mut back = spool.finish().expect("the spool is read back");
    let mut got = Vec::new();
    for want in &records {
        assert!(back.next_record(&mut got).expect("a record is read"));
        assert!(&got[..] == *want, "a record came back changed");
    }
    assert!(
        !back.next_record(&mut got).expect("the end is read"),
        "more records than were given"
    );
}

/// The frames of `data` the programme decoder takes: whole syncframes, from
/// the first that parses, at most [`MAX_FRAMES`].
fn syncframes(data: &[u8]) -> Vec<(&[u8], FrameHeader)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() && out.len() < MAX_FRAMES {
        let Ok(header) = FrameHeader::parse(&data[at..]) else {
            at += 1;
            continue;
        };
        let Some(frame) = data.get(at..at + header.frame_bytes) else {
            break;
        };
        at += header.frame_bytes.max(1);
        out.push((frame, header));
    }
    out
}

/// Every group a programme decoder hands out, as text, its samples by
/// digest; the result of each push and of the end; and the counters.
fn programme_said(mut decoder: ProgramDecoder, frames: &[(&[u8], FrameHeader)]) -> Vec<String> {
    let mut said = Vec::new();
    let take = |decoder: &mut ProgramDecoder, said: &mut Vec<String>| {
        while let Some(frame) = decoder.pop() {
            let channels = frame.channels();
            assert!(channels <= MAX_PROGRAM_CHANNELS);
            let samples = frame.samples();
            let mut digest = 0xcbf2_9ce4_8422_2325u64;
            for i in 0..channels {
                assert_eq!(frame.channel(i).len(), samples);
                for v in frame.channel(i) {
                    digest = (digest ^ u64::from(v.to_bits())).wrapping_mul(0x0100_0000_01b3);
                }
            }
            said.push(format!(
                "group {} {:?} changed {} {digest:x}",
                frame.index, frame.layout, frame.layout_changed
            ));
        }
    };
    for (bytes, header) in frames {
        said.push(format!(
            "{:?}",
            decoder.push(bytes, header).map_err(|e| e.to_string())
        ));
        take(&mut decoder, &mut said);
    }
    // a frame that waits for the next is let go and popped as after a push;
    // nothing waits unless the decorrelation is on
    said.push(format!(
        "{:?}",
        decoder.settle(None).map_err(|e| e.to_string())
    ));
    take(&mut decoder, &mut said);
    said.push(format!("{:?}", decoder.finish().map_err(|e| e.to_string())));
    take(&mut decoder, &mut said);
    assert!(decoder.stats().max_pending_groups <= MAX_PENDING_GROUPS);
    said.push(format!("{:?}", decoder.stats()));
    said
}

/// The programme decoder made with the default configuration is the one
/// made with `new`, group for group, sample for sample and count for count;
/// and made with any programme and either layout policy, it never panics
/// and keeps its bound on the groups it holds. The first byte of the input
/// picks the programme.
///
/// With the decorrelation off, the decoder that holds each independent
/// frame until the next frame, as the decorrelation makes it do, is the one
/// that does not, group for group, sample for sample and count for count,
/// under either policy, each group a push later; and with the decorrelation
/// on it never panics and keeps the same bound.
pub fn eac3_program_config(data: &[u8]) {
    for crc in CRC_POLICIES {
        eac3_program_config_with(data, crc);
    }
}

fn eac3_program_config_with(data: &[u8], crc: OnCrcError) {
    use oadec_eac3::{Decorrelation, LayoutPolicy, ProgramConfig};
    let Some((&first, stream)) = data.split_first() else {
        return;
    };
    let options = Options {
        dither: false,
        tpnp: true,
        ecpl_full: false,
        block_info: false,
        samples: true,
    };
    let frames = syncframes(stream);
    let configured = |config| ProgramDecoder::with_config(options, config).with_crc_policy(crc);
    assert_eq!(
        programme_said(ProgramDecoder::new(options).with_crc_policy(crc), &frames),
        programme_said(configured(ProgramConfig::default()), &frames),
        "the default configuration is not what new makes"
    );
    for layout in [LayoutPolicy::Fixed, LayoutPolicy::Follow] {
        let config = ProgramConfig {
            programme: Some(first % 9),
            layout,
            ..ProgramConfig::default()
        };
        programme_said(configured(config), &frames);
        // the configuration above, whose decorrelation is off
        let plain = config;
        // the groups come out a push later, which a push that went well
        // does not show
        let went_well = format!("{:?}", Ok::<(), String>(()));
        let delivered = |said: Vec<String>| -> Vec<String> {
            said.into_iter().filter(|s| *s != went_well).collect()
        };
        assert_eq!(
            delivered(programme_said(configured(plain).deferring(), &frames)),
            delivered(programme_said(configured(plain), &frames)),
            "holding the independent frame for its scope changed the decode with the decorrelation off"
        );
        let decorrelated = ProgramConfig {
            decorrelation: Decorrelation::Experimental,
            ..plain
        };
        programme_said(configured(decorrelated), &frames);
    }
}

/// A file whose reads give `size` bytes at a time at most.
#[derive(Debug)]
struct InPieces<'a> {
    file: std::io::Cursor<&'a [u8]>,
    size: usize,
}

impl std::io::Read for InPieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.size);
        self.file.read(&mut buf[..n])
    }
}

impl std::io::Seek for InPieces<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// What a check of a master says does not depend on how its files are read,
/// and it lists no more findings of a rule than it counts, and no more than
/// twenty. `check` is given the size of the reads.
fn master(check: impl Fn(usize) -> Result<Report, CheckError>) {
    let whole = check(usize::MAX);
    assert_eq!(format!("{whole:?}"), format!("{:?}", check(7)));
    let Ok(report) = whole else {
        return;
    };
    for (&rule, &count) in report.counts() {
        let listed = report.listed().iter().filter(|f| f.rule == rule).count();
        assert_eq!(listed as u64, count.min(20), "{rule:?}");
    }
    let classes = [Class::Error, Class::Warning].map(|class| report.count(class));
    let counted: u64 = report.counts().values().sum();
    assert_eq!(classes[0] + classes[1], counted);
}

/// A DAMF set, whose three files [`crate::masters::PART`] parts; without the
/// second there is no audio.
pub fn master_damf(data: &[u8]) {
    let mut parts = data.splitn(3, |&b| b == crate::masters::PART);
    let header = parts.next().unwrap_or_default();
    let metadata = parts.next().unwrap_or_default();
    let audio = parts.next();
    master(|size| {
        let file = |bytes| InPieces {
            file: std::io::Cursor::new(bytes),
            size,
        };
        check_damf(file(header), file(metadata), audio.map(file))
    });
    // the reader of `compare --metadata`: one answer however it is read, and
    // no number past its limits
    let read = |size| {
        let file = |bytes| InPieces {
            file: std::io::Cursor::new(bytes),
            size,
        };
        let mut all = Vec::new();
        let set = read_updates(
            file(header),
            file(metadata),
            audio.map(file),
            |elements, update| {
                let of_bed = elements.bed.iter().any(|(id, _)| *id == update.id);
                assert!(of_bed || elements.objects.contains(&update.id));
                all.push(update);
                Ok(())
            },
        );
        (set, all)
    };
    let (set, all) = read(usize::MAX);
    assert_eq!(format!("{:?}", (&set, &all)), format!("{:?}", read(7)));
    if let Ok(set) = set {
        assert!((1..=inspect::MAX_RATE).contains(&set.sample_rate));
        let names: std::collections::BTreeSet<_> =
            set.elements.bed.iter().map(|(_, name)| name).collect();
        assert!(names.len() == set.elements.bed.len() && names.iter().all(|n| !n.is_empty()));
        let ids = set.elements.bed.iter().map(|(id, _)| id);
        let ids: Vec<_> = ids.chain(&set.elements.objects).collect();
        let apart: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(apart.len(), ids.len(), "an id is of one element");
    }
    for update in all {
        let place = update.pos.into_iter().flatten().chain(update.size);
        assert!(place.into_iter().all(|x| x.abs() <= inspect::MAX_PLACE));
        // neither infinity up nor what is no number
        assert!(update.gain.is_none_or(|db| db <= inspect::MAX_GAIN_DB));
        assert!(update.sample + u64::from(update.ramp.unwrap_or(0)) < inspect::MAX_SAMPLE);
    }
}

/// An ADM BWF file.
pub fn master_adm(data: &[u8]) {
    master(|size| {
        check_adm(InPieces {
            file: std::io::Cursor::new(data),
            size,
        })
    });
}

/// A Matroska input: its tracks, and the bytes of each that is read. The
/// first byte of the input says how large the reads are, of the input and of
/// the track. What has to hold:
///
/// - a pipe in pieces and a file that seeks give one answer, but for a list
///   of tracks a pipe cannot go back to;
/// - no track gives more than was put in, each frame taken with the header
///   that was stripped from it, nor more frames than its blocks can lace;
/// - every error that is read past has cost some of the input, and an end is
///   an end however often it is asked for;
/// - the count of what was given is what was given, and the list of
///   anomalies stays within its limit.
pub fn mkv_demux(data: &[u8]) {
    use oadec_mkv::{Demux, Ending, Error, TrackKey, limits};
    use std::io::{Cursor, Read};

    /// What a track gave: its bytes, what the reader said of them and of
    /// the end, and the timestamps.
    type Told = (Vec<u8>, String, String);

    fn drain<R: Read>(demux: Demux<R>, key: TrackKey, input: usize, size: usize) -> Option<Told> {
        let mut reader = demux.select(key).ok()?;
        let mut said = String::new();
        let mut errors = 0;
        let mut bytes = Vec::new();
        let mut buf = vec![0; size];
        let mut place = 0;
        loop {
            let read = reader.read(&mut buf);
            if let Ok(n) = read {
                bytes.extend_from_slice(&buf[..n]);
            }
            let summary = reader.summary();
            assert_eq!(summary.bytes, bytes.len() as u64);
            assert!(summary.frames <= summary.blocks * 256);
            // what the input holds and what is put back before it; the frame
            // that is on its way may have only the latter
            let most = input * (1 + limits::STRIPPED_RATIO as usize) + limits::STRIPPED;
            assert!(bytes.len() <= most, "more bytes than the input has");
            assert!(place <= reader.input_offset(), "it goes back");
            place = reader.input_offset();
            assert!(place <= input as u64, "past the end of the input");
            match read {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    errors += 1;
                    assert!(errors <= input, "more errors than the input has bytes");
                    said += &e.to_string();
                    if !matches!(Error::of(&e), Some(Error::Damaged { resumes: true, .. })) {
                        break;
                    }
                }
            }
        }
        let (summary, timing) = (reader.summary(), reader.timing());
        assert!(timing.anomalies.len() <= limits::ANOMALIES);
        assert!(timing.anomaly_count <= summary.blocks);
        said += &format!("{summary:?}");
        let clean = matches!(reader.ending(), Some(Ending::Clean));
        let times = format!("{timing:?}");
        assert_eq!(reader.read(&mut buf).is_ok_and(|n| n == 0), clean);
        Some((bytes, said, times))
    }

    let Some((&first, file)) = data.split_first() else {
        return;
    };
    let most = 1 + usize::from(first) * 37;
    let pipe = || {
        Demux::probe(Cut {
            bytes: file,
            at: 0,
            next: || most,
        })
    };
    let seeking = || Demux::probe_seekable(Cursor::new(file));
    let from_pipe = pipe();
    let scale = |demux: &Result<Demux<_>, Error>| demux.as_ref().ok()?.timestamp_scale_ns();
    // a pipe cannot go back for the scale of the timestamps either
    let pipe_scale = from_pipe.as_ref().ok().and_then(Demux::timestamp_scale_ns);
    let one_clock = scale(&seeking()) == pipe_scale;
    let list = |demux: &Result<_, Error>| match demux {
        Ok(tracks) => format!("{tracks:?}"),
        Err(error) => error.to_string(),
    };
    let tracks = seeking().map(|demux| demux.tracks().to_vec());
    let piped = !matches!(from_pipe, Err(Error::TracksAfterClusters));
    if piped {
        let from_pipe = from_pipe.map(|demux| demux.tracks().to_vec());
        assert_eq!(list(&tracks), list(&from_pipe), "the ways in differ");
    }
    let Ok(tracks) = tracks else {
        return;
    };
    assert!(tracks.len() <= limits::TRACKS);
    for track in tracks.iter().take(8) {
        let key = track.key();
        let whole = drain(seeking().expect("as before"), key, file.len(), 1 << 16);
        assert_eq!(whole.is_some(), track.unsupported.is_none());
        if piped {
            let pieces = drain(pipe().expect("as before"), key, file.len(), most);
            let but_times = |told: &Option<Told>| {
                let (bytes, said, _) = told.as_ref()?;
                Some((bytes.clone(), said.clone()))
            };
            let same = but_times(&whole) == but_times(&pieces);
            assert!(same, "a file and a pipe differ");
            assert!(!one_clock || whole == pieces, "they tell other times");
        }
    }
}

/// An MP4 input: its tracks, and the bytes of each that is read. The first
/// byte of the input says how large the reads are, of the input and of the
/// track. What has to hold:
///
/// - a pipe in pieces and a file that seeks give one answer and end at one
///   place, but for a list of tracks a pipe cannot go back to and for tables
///   that are too large to be held of one;
/// - what a track gives is in the input where its marks say, in the order of
///   the input and no byte twice, so never more than was put in;
/// - every error that is read past is one of a sample, and an end is an end
///   however often it is asked for;
/// - the count of what was given is what was given, and every list, name and
///   language stays within its limit.
pub fn mp4_demux(data: &[u8]) {
    use oadec_mp4::{Demux, Ending, Error, TrackKey, limits};
    use std::io::{Cursor, Read};

    /// What a track gave: its bytes, and what the reader said of them, of
    /// the end, of the times and of how far it came in the input.
    type Told = (Vec<u8>, String);

    fn drain<R: Read>(
        demux: Demux<R>,
        key: TrackKey,
        file: &[u8],
        size: usize,
    ) -> Result<Told, Error> {
        let mut reader = demux.select(key)?;
        let mut said = String::new();
        let mut errors = 0;
        let mut bytes = Vec::new();
        let mut marks = Vec::new();
        let mut buf = vec![0; size];
        let mut place = 0;
        loop {
            let read = reader.read(&mut buf);
            if let Ok(n) = read {
                bytes.extend_from_slice(&buf[..n]);
            }
            marks.extend(reader.take_marks());
            assert_eq!(reader.summary().bytes, bytes.len() as u64);
            assert!(place <= reader.input_offset(), "it goes back");
            place = reader.input_offset();
            assert!(place <= file.len() as u64, "past the end of the input");
            match read {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    errors += 1;
                    said += &e.to_string();
                    if !matches!(Error::of(&e), Some(Error::Damaged { resumes: true, .. })) {
                        break;
                    }
                }
            }
        }
        let (summary, timing) = (reader.summary(), reader.timing());
        assert!(summary.samples <= bytes.len() as u64, "a sample of nothing");
        assert!(errors <= summary.samples + 2, "more errors than samples");
        assert!(timing.anomalies.len() <= limits::ANOMALIES);
        assert!(timing.anomaly_count <= summary.samples + 1);
        said += &format!("{summary:?} {timing:?} {marks:?} {place}");
        // each mark is where a run of the track begins, in both
        let ends = marks.iter().skip(1).map(|mark| mark.track_offset);
        let ends = ends.chain([bytes.len() as u64]);
        let mut reached = 0;
        for (mark, end) in marks.iter().zip(ends) {
            if reader.marks_lost() > 0 {
                break;
            }
            assert!(mark.input_offset >= reached, "a byte twice");
            let run = &bytes[mark.track_offset as usize..end as usize];
            // the last may begin where a cut input has no more bytes
            let from = file.get(mark.input_offset as usize..).unwrap_or_default();
            assert!(from.starts_with(run), "not what the input has there");
            reached = mark.input_offset + run.len() as u64;
        }
        let clean = matches!(reader.ending(), Some(Ending::Clean));
        assert_eq!(reader.read(&mut buf).is_ok_and(|n| n == 0), clean);
        Ok((bytes, said))
    }

    let Some((&first, file)) = data.split_first() else {
        return;
    };
    let most = 1 + usize::from(first) * 37;
    let pipe = || {
        Demux::probe(Cut {
            bytes: file,
            at: 0,
            next: || most,
        })
    };
    let seeking = || Demux::probe_seekable(Cursor::new(file));
    let from_pipe = pipe();
    let list = |demux: &Result<_, Error>| match demux {
        Ok(tracks) => format!("{tracks:?}"),
        Err(error) => error.to_string(),
    };
    let tracks = seeking().map(|demux| demux.tracks().to_vec());
    let piped = !matches!(from_pipe, Err(Error::MovieAfterMedia));
    if piped {
        let from_pipe = from_pipe.map(|demux| demux.tracks().to_vec());
        assert_eq!(list(&tracks), list(&from_pipe), "the ways in differ");
    }
    let Ok(tracks) = tracks else {
        return;
    };
    assert!(tracks.len() <= limits::TRACKS);
    for track in &tracks {
        let edits = track.edits.as_ref().map_or(0, |edits| edits.entries.len());
        assert!(edits <= limits::EDITS);
        assert!(track.name.as_ref().map_or(0, String::len) <= limits::NAME);
        assert!(track.language.len() <= limits::LANGUAGE);
    }
    for track in tracks.iter().take(8) {
        let key = track.key();
        let whole = drain(seeking().expect("as before"), key, file, 1 << 16);
        assert!(whole.is_err() || track.unsupported.is_none());
        if piped {
            let pieces = drain(pipe().expect("as before"), key, file, most);
            if matches!(pieces, Err(Error::TablesTooLarge { .. })) {
                continue;
            }
            let [whole, pieces] = [whole, pieces].map(|told| told.map_err(|e| e.to_string()));
            assert!(whole == pieces, "a file and a pipe differ");
        }
    }
}
