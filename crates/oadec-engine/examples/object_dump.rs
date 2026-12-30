//! Dump the object reader's PCM and parsed OAMD without a file writer.

use std::{
    env,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::Path,
};

use anyhow::{Result, bail};
use oadec_emdf::oamd::{Balance, Distance, Element, Gain, Oamd, TRIM_DB, TrimConfig};
use oadec_engine::object_stream::{
    ObjectColumn, ObjectEnd, ObjectEvent, ObjectSink, ObjectStreamOptions, SinkResult,
    decode_object_reader,
};
use serde_json::{Value, json};

fn trim_code(db: Option<f32>) -> Option<usize> {
    db.map(|value| {
        TRIM_DB
            .iter()
            .position(|&candidate| candidate == value)
            .expect("parsed trim belongs to the OAMD quantizer")
    })
}

fn balance_code(b: Balance) -> (bool, u8) {
    (b.sign > 0, (16.0 * b.amount) as u8 - 1)
}

fn trim_config(c: &TrimConfig) -> Value {
    json!({
        "default": c.default_trim, "disabled": c.disable_trim,
        "centre_code": trim_code(c.centre_db), "surround_code": trim_code(c.surround_db),
        "height_code": trim_code(c.height_db),
        "overhead_balance": c.balance_top_bottom.map(balance_code),
        "listener_balance": c.balance_listener.map(balance_code),
        "reserved": [c.surround_reserved, c.height_reserved],
    })
}

fn payload(oamd: &Oamd) -> Value {
    let elements: Vec<_> = oamd
        .elements
        .iter()
        .map(|md| {
            let body = match &md.element {
                Element::Object(o) => {
                    let blocks: Vec<_> = o
                        .timing
                        .blocks
                        .iter()
                        .map(|b| [u16::from(b.block_offset_factor), b.ramp_duration])
                        .collect();
                    let updates: Vec<Vec<_>> = o
                        .objects
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|b| {
                                    let r = &b.render;
                                    // The parser has already resolved reuse and differential coding.
                                    // Recover the quantizer code where it preserves the value exactly.
                                    let gain = match b.basic.gain {
                                        Gain::MinusInfinity => None,
                                        Gain::Db(0) => Some(-1),
                                        Gain::Db(db) if db > 0 => Some(15 - db),
                                        Gain::Db(db) => Some(14 - db),
                                    };
                                    json!([
                                        b.not_active,
                                        b.in_bed_or_isf,
                                        gain,
                                        (b.basic.priority * 32.0) as u8,
                                        r.position_code,
                                        r.zone_constraints,
                                        r.enable_elevation,
                                        r.snap,
                                        r.size.map(|s| (s * 31.0).round() as u8),
                                        r.screen_ref.map(|s| [s.screen_factor, s.depth_factor]),
                                        match r.distance {
                                            Distance::Unspecified => Value::Null,
                                            Distance::Infinity => json!("infinity"),
                                            Distance::Factor(f) => json!(f),
                                        },
                                        b.additional_table_data,
                                        r.size_reserved,
                                    ])
                                })
                                .collect()
                        })
                        .collect();
                    json!({"type": "object", "sample_offset": o.timing.sample_offset,
                           "timing": blocks, "updates": updates, "reserved": o.reserved})
                }
                Element::Trim(t) => json!({
                    "type": "trim", "warp": t.warp_mode, "mode": t.global_trim_mode,
                    "reserved": t.reserved, "bypass": t.disable_per_object,
                    "configs": t.configs.iter().map(trim_config).collect::<Vec<_>>(),
                }),
                Element::ExtendedObject(e) => json!({
                    "type": "extended", "precision": e.ext_precision, "divergence": e.divergence,
                    "reserved": e.reserved_divergence.iter().chain(&e.reserved_divergence_codes)
                        .map(|r| (r.object, r.block, r.code)).collect::<Vec<_>>(),
                }),
                Element::Unknown(bytes) => json!({"type": "unknown", "bytes": bytes}),
            };
            json!({"id": md.id, "alternate": md.alternate_id, "size_bytes": md.size_bytes,
                   "size_ok": md.size_ok, "discard_unknown": md.discard_unknown,
                   "padding_zero": md.padding_zero, "padding_bits": md.padding_bits, "body": body})
        })
        .collect();
    json!({
        "version": oamd.version, "object_count": oamd.object_count,
        "beds": oamd.program.beds.iter().map(|b| b.channels.iter().map(|c| format!("{c:?}"))
            .collect::<Vec<_>>()).collect::<Vec<_>>(),
        "isf": oamd.program.isf_index, "dynamic": oamd.program.dynamic_objects,
        "distribute": oamd.program.bed_chan_distribute, "reserved": oamd.program.reserved_data,
        "alternate": oamd.alternate_object_data_present, "padding_zero": oamd.padding_zero,
        "elements": elements,
    })
}

struct Dump {
    events: BufWriter<Box<dyn Write>>,
    pcm: BufWriter<Box<dyn Write>>,
    bytes: Vec<u8>,
}

impl Dump {
    fn record(&mut self, value: &Value) -> SinkResult {
        serde_json::to_writer(&mut self.events, value)?;
        self.events.write_all(b"\n")?;
        Ok(())
    }
}

impl ObjectSink for Dump {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        let value = match event {
            ObjectEvent::Opened(c) => {
                let columns: Vec<_> = c
                    .columns
                    .iter()
                    .map(|col| match col {
                        ObjectColumn::Bed { instance, channel } => {
                            json!(["bed", instance, format!("{channel:?}")])
                        }
                        ObjectColumn::Isf { format, index } => json!(["isf", index, format]),
                        ObjectColumn::Dynamic { index } => json!(["object", index]),
                        _ => json!(["unknown"]),
                    })
                    .collect();
                json!({"event": "opened", "schema": 1, "codec": format!("{:?}", c.codec),
                       "rate": c.sample_rate, "first": c.first_sample, "section": c.section,
                       "columns": columns})
            }
            ObjectEvent::Finding(f) => json!({"event": "finding", "finding": format!("{f:?}")}),
            ObjectEvent::Metadata(m) => json!({
                "event": "oamd", "unit": m.unit, "ordinal": m.ordinal, "base": m.base_sample,
                "offset": m.container_offset, "first": m.first_sample, "size_ok": m.size_ok,
                "matched": m.matched_columns,
                "crc": m.carrier_crc.map(|c| format!("{c:?}")), "payload": payload(m.payload),
            }),
            ObjectEvent::Pcm(p) => {
                self.bytes.clear();
                self.bytes
                    .extend(p.pcm.iter().flat_map(|v| v.to_le_bytes()));
                self.pcm.write_all(&self.bytes)?;
                json!({"event":"pcm", "first": p.first_sample, "frames": p.frames, "unit": p.unit})
            }
            _ => json!({"event": "unknown"}),
        };
        self.record(&value)
    }
}

fn output(path: &Path) -> io::Result<BufWriter<Box<dyn Write>>> {
    let out: Box<dyn Write> = if path == Path::new("-") {
        Box::new(io::stdout().lock())
    } else {
        Box::new(OpenOptions::new().write(true).create_new(true).open(path)?)
    };
    Ok(BufWriter::with_capacity(256 << 10, out))
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [input, events, pcm] = args.as_slice() else {
        bail!("usage: object_dump INPUT EVENTS.jsonl PCM.i32le (one output may be -)");
    };
    if events == pcm {
        bail!("the event and PCM outputs must be distinct");
    }
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(input)?)
    };
    let mut dump = Dump {
        events: output(Path::new(events))?,
        pcm: output(Path::new(pcm))?,
        bytes: Vec::new(),
    };
    let end = decode_object_reader(reader, &ObjectStreamOptions::default(), &mut dump)?;
    let (stats, stop) = match end {
        ObjectEnd::Complete(stats) => (stats, None),
        ObjectEnd::Stopped { stats, change, .. } => (stats, Some(format!("{:?}", change.reason))),
        _ => bail!("the reader ended in a way this example does not know"),
    };
    dump.pcm.flush()?;
    dump.record(
        &json!({"event": "end", "frames": stats.samples, "payloads": stats.payloads,
                        "errors": stats.errors, "stop": stop}),
    )?;
    dump.events.flush()?;
    Ok(())
}
