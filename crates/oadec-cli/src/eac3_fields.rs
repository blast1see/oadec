//! `oadec eac3-fields --json`: where each part of every E-AC-3 syncframe
//! sits, as bit ranges from the first bit of the frame.
//!
//! A tool that changes one region of a frame on purpose (a mantissa, a
//! dialogue level, a byte of a payload, a protection word) has to know which
//! bits that region is and which it is not, and has to know it from the same
//! parse every other command makes. This prints what the parser already
//! records and nothing it would have to guess: the audio blocks end where the
//! parser ended them, a skip field starts where the parser read it, an EMDF
//! container stands where the walk over skip fields found its sync word.
//!
//! A few fixed positions come from the syntax tables rather than from a
//! record, because they never move: the fields of the E-AC-3 `bsi` up to
//! `dialnorm` (ETSI TS 102 366 V1.4.1, clause E.1.2.2), and the frame tail,
//! read from the end of the frame (`auxdatal`, `auxdatae`, `crcrsv`, `crc2`,
//! clauses 4.3.4 and E.1.2.6). Each of them is checked against the parsed
//! value where the parser keeps one, so a position that disagrees with the
//! parse is not printed.
//!
//! What the parser does not record is printed as `null`, never as a
//! reconstruction. `infomdat` is printed where the `bsi` parse recorded it
//! (`Bsi::infomdate_bit`, `Bsi::infomdat_span`), and `null` in a frame whose
//! `infomdate` is 0.
//!
//! Every range is half-open, `[start, end)`, in bits from the first bit of
//! the syncframe (its sync word).

// A command that prints as it goes and is not offered as a call.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::Write;

use anyhow::Result;
use oadec_eac3::frame::{Frame, Noise, Options as FrameOptions};
use oadec_eac3::{FrameHeader, StreamType, Syntax};
use oadec_emdf::container;
use oadec_engine::eac3::for_each_frame;
use oadec_engine::source::Source;
use serde_json::{Value, json};

/// The schema of the output; changes when a key changes meaning.
pub const SCHEMA: &str = "oadec-eac3-fields/1";

/// Bits of the wrapper in front of an EMDF container in a skip field:
/// `syncword` and `emdf_container_length`, 16 bits each (clause H.2.1).
const WRAPPER_BITS: usize = 32;

/// Fixed fields of an E-AC-3 `syncinfo()` and `bsi()` up to `dialnorm`
/// (TS 102 366 V1.4.1, clause E.1.2.1 and E.1.2.2): name, start bit, width.
const FIXED_BSI: [(&str, usize, usize); 10] = [
    ("syncword", 0, 16),
    ("strmtyp", 16, 2),
    ("substreamid", 18, 3),
    ("frmsiz", 21, 11),
    ("fscod", 32, 2),
    ("numblkscod_or_fscod2", 34, 2),
    ("acmod", 36, 3),
    ("lfeon", 39, 1),
    ("bsid", 40, 5),
    ("dialnorm", 45, 5),
];

fn bit(frame: &[u8], at: usize) -> u32 {
    u32::from(frame[at / 8] >> (7 - at % 8) & 1)
}

fn bits(frame: &[u8], at: usize, n: usize) -> u32 {
    (0..n).fold(0, |v, i| (v << 1) | bit(frame, at + i))
}

fn span(start: usize, end: usize) -> Value {
    json!([start, end])
}

/// The fixed `bsi` fields, each with the value read at its position; a field
/// whose value disagrees with the parsed header is left out and named.
fn fixed_bsi(bytes: &[u8], header: &FrameHeader, parsed: Option<&Frame>) -> (Value, Vec<String>) {
    let mut fields = serde_json::Map::new();
    let mut disagree = Vec::new();
    for (name, at, n) in FIXED_BSI {
        let value = bits(bytes, at, n);
        let expected = match name {
            "syncword" => Some(0x0B77),
            "strmtyp" => Some(match header.stream_type {
                StreamType::Independent => 0,
                StreamType::Dependent => 1,
                StreamType::Converted => 2,
            }),
            "substreamid" => Some(u32::from(header.substream_id)),
            "frmsiz" => Some((header.frame_bytes / 2 - 1) as u32),
            "fscod" => Some(u32::from(header.fscod)),
            "acmod" => Some(u32::from(header.acmod)),
            "lfeon" => Some(u32::from(header.lfeon)),
            "bsid" => Some(u32::from(header.bsid)),
            "dialnorm" => parsed.map(|f| u32::from(f.bsi.dialnorm)),
            _ => None,
        };
        if expected.is_some_and(|e| e != value) {
            disagree.push(format!("{name}: {value} at bit {at}, parsed {expected:?}"));
            continue;
        }
        fields.insert(
            name.into(),
            json!({"span": span(at, at + n), "value": value}),
        );
    }
    (Value::Object(fields), disagree)
}

/// The tail of a syncframe, read from its end: `crc2` is the last 16 bits,
/// `crcrsv` the bit before, `auxdatae` the bit before that, and when it is
/// set, `auxdatal` (14 bits) in front of it and the auxiliary data in front
/// of that (clause 4.3.4, `auxdata()`; clause E.1.2.6, `errorcheck()`).
fn tail(bytes: &[u8], end_bit: usize) -> (Value, usize) {
    let n = bytes.len() * 8;
    let crc2 = n - 16;
    let crcrsv = n - 17;
    let auxdatae = n - 18;
    let mut aux_start = auxdatae;
    let mut auxdatal = Value::Null;
    let mut data = Value::Null;
    if bit(bytes, auxdatae) == 1 && auxdatae >= 14 {
        let at = auxdatae - 14;
        let len = bits(bytes, at, 14) as usize;
        auxdatal = json!({"span": span(at, auxdatae), "value": len});
        if at >= len && at - len >= end_bit {
            aux_start = at - len;
            data = span(aux_start, at);
        } else {
            aux_start = at;
        }
    }
    (
        json!({
            "auxdata": data,
            "auxdatal": auxdatal,
            "auxdatae": {"bit": auxdatae, "value": bit(bytes, auxdatae)},
            "crcrsv": {"bit": crcrsv, "value": bit(bytes, crcrsv)},
            "crc2": span(crc2, n),
        }),
        aux_start,
    )
}

/// The EMDF containers of one skip field and the bytes of it no container
/// takes (`skip_fill`).
fn containers(skip: &[u8], skip_bit: usize, block: usize) -> (Vec<Value>, Vec<Value>) {
    let mut found = Vec::new();
    let mut taken = Vec::new();
    for (i, candidate) in container::candidates(skip) {
        let Ok((c, declared)) = candidate else {
            continue;
        };
        let at = skip_bit + 8 * i;
        let end = at + WRAPPER_BITS + 8 * declared;
        taken.push((i, i + 2 + 2 + declared));
        let body = at + WRAPPER_BITS;
        let payloads: Vec<Value> = c
            .payloads
            .iter()
            .map(|p| {
                let start = at + p.data_bit;
                json!({"id": p.id, "span": span(start, start + 8 * p.data.len())})
            })
            .collect();
        let primary = body + c.protection.bits_offset;
        let primary_end = primary + 8 * c.protection.primary.len();
        let secondary = (!c.protection.secondary.is_empty())
            .then(|| span(primary_end, primary_end + 8 * c.protection.secondary.len()));
        found.push(json!({
            "block": block,
            "span": span(at, end),
            "body": span(body, body + c.len_bits),
            "version": c.version,
            "key_id": c.key_id,
            "payloads": payloads,
            "protection": {
                "primary_code": c.protection.primary_code,
                "secondary_code": c.protection.secondary_code,
                "primary": (primary_end > primary).then(|| span(primary, primary_end)),
                "secondary": secondary,
            },
            "padding": span(body + c.len_bits, end),
        }));
    }
    let mut fill = Vec::new();
    let mut next = 0usize;
    for (a, b) in taken {
        if a > next {
            fill.push(span(skip_bit + 8 * next, skip_bit + 8 * a));
        }
        next = next.max(b);
    }
    if skip.len() > next {
        fill.push(span(skip_bit + 8 * next, skip_bit + 8 * skip.len()));
    }
    (found, fill)
}

/// The fields of one parsed E-AC-3 frame.
fn parsed_fields(bytes: &[u8], frame: &Frame) -> Value {
    let skipflde = frame.skipflde_bit.map(|at| (at, bit(bytes, at)));
    let mut blocks = Vec::new();
    let mut emdf = Vec::new();
    let mut skip_fill = Vec::new();
    let mut start: Option<usize> = None;
    for (b, block) in frame.blocks.iter().enumerate() {
        let Some(info) = block.info.as_ref() else {
            blocks.push(Value::Null);
            continue;
        };
        let skip_bytes = frame.skip_fields.get(b).map_or(&[][..], Vec::as_slice);
        let skip_bit = frame.skip_bits.get(b).copied().unwrap_or(0);
        // TS 102 366 E.1.2.4: skiple is read only when skipflde is set; when
        // it is not, `skip_flag_bit` is where it would have stood and the
        // mantissas begin there.
        let (skiple, skipl, skip, mantissas) = match (skipflde, info.skip_flag_bit) {
            (Some((_, 0)), Some(at)) => (Value::Null, Value::Null, Value::Null, at),
            (Some((_, _)), Some(at)) if bit(bytes, at) == 0 => (
                json!({"bit": at, "value": 0}),
                Value::Null,
                Value::Null,
                at + 1,
            ),
            (Some((_, _)), Some(at)) => {
                let end = skip_bit + 8 * skip_bytes.len();
                (
                    json!({"bit": at, "value": 1}),
                    json!({"span": span(at + 1, at + 10), "value": skip_bytes.len()}),
                    span(skip_bit, end),
                    end,
                )
            }
            _ => (Value::Null, Value::Null, Value::Null, usize::MAX),
        };
        if !skip_bytes.is_empty() {
            let (found, fill) = containers(skip_bytes, skip_bit, b);
            emdf.extend(found);
            skip_fill.extend(fill);
        }
        let mant = (mantissas <= info.end_bit).then(|| span(mantissas, info.end_bit));
        blocks.push(json!({
            "index": b,
            "start": start,
            "end": info.end_bit,
            "skiple": skiple,
            "skipl": skipl,
            "skip": skip,
            "mantissas": mant,
        }));
        start = Some(info.end_bit);
    }
    let (tail, aux_start) = tail(bytes, frame.end_bit);
    json!({
        "bsi_end": frame.bsi.end_bit,
        "infomdate": frame.bsi.infomdate_bit.map(|at| json!({"bit": at, "value": bit(bytes, at)})),
        "infomdat": frame.bsi.infomdat_span.map(|(a, b)| span(a, b)),
        "skipflde": skipflde.map(|(at, v)| json!({"bit": at, "value": v})),
        "blocks": blocks,
        "audio_end": frame.end_bit,
        "emdf": emdf,
        "skip_fill": skip_fill,
        "waste": (aux_start > frame.end_bit).then(|| span(frame.end_bit, aux_start)),
        "tail": tail,
        "crc_ok": frame.crc_ok,
    })
}

/// Prints the fields of every syncframe of `source` as one JSON document.
pub fn run(source: &Source, out: &mut dyn Write) -> Result<()> {
    let mut noise = Noise::default();
    let opts = FrameOptions {
        dither: false,
        block_info: true,
        samples: false,
        ..FrameOptions::default()
    };
    let mut frames = Vec::new();
    let mut group: i64 = -1;
    let mut part = 0usize;
    let (count, sync_errors, skipped) = for_each_frame(source, |offset, bytes, header| {
        if header.stream_type == StreamType::Dependent {
            part += 1;
        } else {
            group += 1;
            part = 0;
        }
        let mut entry = json!({
            "index": frames.len(),
            "group": group,
            "part": part,
            "offset": offset,
            "bytes": bytes.len(),
            "syntax": match header.syntax { Syntax::Ac3 => "ac3", Syntax::Eac3 => "eac3" },
        });
        if header.syntax == Syntax::Eac3 {
            let parsed = Frame::parse(bytes, &mut noise, opts);
            let (fixed, disagree) = fixed_bsi(bytes, header, parsed.as_ref().ok());
            entry["bsi"] = fixed;
            if !disagree.is_empty() {
                entry["bsi_disagrees"] = json!(disagree);
            }
            match parsed {
                Ok(frame) => entry["fields"] = parsed_fields(bytes, &frame),
                Err(e) => entry["error"] = json!(e.to_string()),
            }
        }
        frames.push(entry);
        Ok(())
    })?;
    let doc = json!({
        "schema": SCHEMA,
        "ranges": "half-open [start, end) in bits from the first bit of the syncframe",
        "frames_read": count,
        "sync_errors": sync_errors,
        "bytes_skipped": skipped,
        "frames": frames,
    });
    serde_json::to_writer(&mut *out, &doc)?;
    writeln!(out)?;
    Ok(())
}
