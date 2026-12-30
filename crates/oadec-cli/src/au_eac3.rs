//! `oadec au` on an AC-3 or E-AC-3 stream: one frame, field by field, with
//! where each part sits in the file -- the place a finding of `verify` points
//! to, opened up.
//!
//! A frame is what `verify` counts as one: an AC-3 syncframe, or an
//! independent substream 0 of E-AC-3 and every syncframe after it up to the
//! next one (the dependent substreams of its programme and any further
//! programmes; clause E.1.3.1.2). Each syncframe is printed with its header
//! and `bsi`, how far the parse went, its blocks as the parser recorded them,
//! and what it breaks of the constraints the standard puts on an encoder,
//! under the rule `verify` files it under.

// A command that prints as it goes and is not offered as a call.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use anyhow::{Result, anyhow};
use oadec_eac3::frame::{Block, Frame, Noise, Options as FrameOptions};
use oadec_eac3::{Bsi, FrameHeader, RuleId, StreamType, Syntax};
use oadec_engine::eac3::for_each_frame;
use oadec_engine::source::Source;
use serde_json::{Value, json};

/// The walk stops once the frame is described; this is how it says so.
#[derive(Debug)]
struct Stop;

impl core::fmt::Display for Stop {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("stop")
    }
}

impl std::error::Error for Stop {}

fn stream_type(header: &FrameHeader) -> &'static str {
    match (header.syntax, header.stream_type) {
        (Syntax::Ac3, _) => "ac3",
        (_, StreamType::Independent) => "independent",
        (_, StreamType::Dependent) => "dependent",
        (_, StreamType::Converted) => "converted",
    }
}

fn bsi_fields(bsi: &Bsi) -> Value {
    json!({
        "bsmod": bsi.bsmod,
        "dialnorm": bsi.dialnorm,
        "compr": bsi.compr,
        "dialnorm2": bsi.dialnorm2,
        "compr2": bsi.compr2,
        "cmixlev": bsi.cmixlev,
        "surmixlev": bsi.surmixlev,
        "dsurmod": bsi.dsurmod,
        "chanmap": bsi.chanmap,
        "mixmdate": bsi.mixing_metadata,
        "infomdate": bsi.info_metadata,
        "addbsi_bytes": bsi.addbsi.len(),
        "joc_extension": bsi.joc_extension().map(|(flag, complexity)| json!({
            "flag": flag, "complexity": complexity,
        })),
        "end_bit": bsi.end_bit,
    })
}

fn block_fields(index: usize, block: &Block) -> Value {
    let Some(info) = &block.info else {
        return json!({ "block": index });
    };
    let mut v = json!({
        "block": index,
        "end_bit": info.end_bit,
        "blksw": block.blksw,
        "dithflag": info.dithflag,
        "chexpstr": info.chexpstr,
        "endmant": info.endmant,
        "csnroffst": info.csnroffst,
        "fsnroffst": info.fsnroffst,
        "fgaincod": info.fgaincod,
        "deltbae": info.deltbae,
        "rematflg": info.rematflg,
        "skip_bytes": info.skip_len,
        "cplinu": info.cplinu,
        "spxinu": info.spxinu,
    });
    if info.cplinu {
        v["coupling"] = json!({
            "ecplinu": info.ecplinu,
            "chincpl": info.chincpl,
            "cplbegf": info.cplbegf,
            "cplendf": info.cplendf,
            "ncplbnd": info.ncplbnd,
            "phsflginu": info.phsflginu,
            "cplexpstr": info.cplexpstr,
        });
    }
    if info.spxinu {
        v["spectral_extension"] = json!({
            "chinspx": info.chinspx,
            "begin": info.spx_begin,
            "end": info.spx_end,
            "bands": info.nspxbnds,
        });
    }
    v
}

fn coverage(frame: &Frame) -> Vec<&'static str> {
    let c = &frame.coverage;
    [
        (c.coupling, "coupling"),
        (c.enhanced_coupling, "enhanced coupling"),
        (c.spectral_extension, "spectral extension"),
        (c.aht, "AHT"),
        (c.transient_pre_noise, "transient pre-noise processing"),
        (c.block_switching, "block switching"),
        (c.dither, "dither"),
        (c.delta_allocation, "delta bit allocation"),
        (c.skip_fields, "skip fields"),
        (c.rematrixing, "rematrixing"),
    ]
    .into_iter()
    .filter_map(|(used, name)| used.then_some(name))
    .collect()
}

fn breaches(list: &[oadec_eac3::Breach]) -> Vec<Value> {
    list.iter()
        .map(|b| {
            let rule = RuleId::of_breach(b.kind).info();
            json!({
                "rule": rule.id,
                "severity": rule.severity.name(),
                "block": b.block,
                "bit": b.bit,
                "message": b.message(),
            })
        })
        .collect()
}

/// One syncframe, from its first byte at `offset` in the file.
fn describe(offset: u64, bytes: &[u8], header: &FrameHeader) -> Value {
    let mut v = json!({
        "offset": offset,
        "bytes": header.frame_bytes,
        "syntax": if header.syntax == Syntax::Ac3 { "AC-3" } else { "E-AC-3" },
        "stream_type": stream_type(header),
        "substream": header.substream_id,
        "sample_rate": header.sample_rate,
        "blocks": header.blocks,
        "acmod": header.acmod,
        "lfeon": header.lfeon,
        "bsid": header.bsid,
        "frmsizecod": header.frmsizecod,
    });
    let opts = FrameOptions {
        block_info: true,
        ..FrameOptions::default()
    };
    match Frame::parse_partial(bytes, &mut Noise::default(), opts) {
        Ok(frame) => {
            v["bsi"] = bsi_fields(&frame.bsi);
            v["parse"] = json!({
                "complete": true,
                "end_bit": frame.end_bit,
                "frame_bits": header.frame_bytes * 8,
            });
            v["crc_ok"] = json!(frame.crc_ok);
            v["tail_overrun"] = json!(frame.tail_overrun);
            v["auxdata_bytes"] = json!(frame.auxdata.len());
            v["tools"] = json!(coverage(&frame));
            v["audio_blocks"] = frame
                .blocks
                .iter()
                .enumerate()
                .map(|(i, b)| block_fields(i, b))
                .collect();
            v["breaches"] = json!(breaches(&frame.breaches));
        }
        Err(partial) => {
            v["bsi"] = partial.bsi.as_ref().map_or(Value::Null, bsi_fields);
            v["parse"] = json!({
                "complete": false,
                "error": partial.error.to_string(),
                "bit": partial.bit,
                "frame_bits": header.frame_bytes * 8,
            });
            v["audio_blocks"] = partial
                .blocks
                .iter()
                .enumerate()
                .map(|(i, b)| block_fields(i, b))
                .collect();
            v["breaches"] = json!(breaches(&partial.breaches));
        }
    }
    v
}

/// Whether a syncframe opens a frame as `verify` counts them.
fn opens(header: &FrameHeader) -> bool {
    header.syntax == Syntax::Ac3
        || (header.stream_type != StreamType::Dependent && header.substream_id == 0)
}

fn print_text(v: &Value) {
    let line = |label: &str, text: String| println!("{label:<19}{text}");
    line(
        "Frame:",
        format!(
            "{} at byte {} (0x{:X}), {} bytes, {:.3} s",
            v["frame"],
            v["offset"],
            v["offset"].as_u64().unwrap_or(0),
            v["bytes"],
            v["seconds"].as_f64().unwrap_or(0.0),
        ),
    );
    for s in v["syncframes"].as_array().into_iter().flatten() {
        line(
            "Syncframe:",
            format!(
                "{} {} substream {} at 0x{:X}, {} bytes; {} Hz, {} blocks, acmod {}, lfeon {}, bsid {}",
                s["syntax"].as_str().unwrap_or(""),
                s["stream_type"].as_str().unwrap_or(""),
                s["substream"],
                s["offset"].as_u64().unwrap_or(0),
                s["bytes"],
                s["sample_rate"],
                s["blocks"],
                s["acmod"],
                s["lfeon"],
                s["bsid"],
            ),
        );
        line("  bsi:", s["bsi"].to_string());
        let parse = &s["parse"];
        if parse["complete"].as_bool() == Some(true) {
            line(
                "  parse:",
                format!(
                    "complete, audio blocks end at bit {} of {}; crc {}{}",
                    parse["end_bit"],
                    parse["frame_bits"],
                    if s["crc_ok"].as_bool() == Some(true) {
                        "ok"
                    } else {
                        "FAILS"
                    },
                    if s["tail_overrun"].as_bool() == Some(true) {
                        ", the blocks run into the tail"
                    } else {
                        ""
                    },
                ),
            );
            let tools: Vec<_> = s["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            line(
                "  tools:",
                if tools.is_empty() {
                    "none".to_string()
                } else {
                    tools.join(", ")
                },
            );
        } else {
            line(
                "  parse:",
                format!(
                    "fails at bit {} of {}: {}",
                    parse["bit"],
                    parse["frame_bits"],
                    parse["error"].as_str().unwrap_or("")
                ),
            );
        }
        for b in s["audio_blocks"].as_array().into_iter().flatten() {
            line(&format!("  block {}:", b["block"]), b.to_string());
        }
        let found = s["breaches"].as_array().map_or(&[][..], Vec::as_slice);
        if found.is_empty() {
            line("  breaches:", "none".to_string());
        }
        for b in found {
            line(
                "  breach:",
                format!(
                    "{} ({}): {}",
                    b["rule"].as_str().unwrap_or(""),
                    b["severity"].as_str().unwrap_or(""),
                    b["message"].as_str().unwrap_or("")
                ),
            );
        }
    }
}

/// Runs the command on frame `index` of `source`.
pub fn run(source: &Source, index: u64, json_out: bool) -> Result<()> {
    let mut seen = 0u64;
    let mut started = false;
    let mut found: Option<Value> = None;
    let walk = for_each_frame(source, |offset, bytes, header| {
        if opens(header) {
            if found.is_some() {
                return Err(anyhow::Error::new(Stop));
            }
            if started {
                seen += 1;
            }
            started = true;
        }
        if !started || seen != index {
            return Ok(());
        }
        let v = found.get_or_insert_with(|| {
            let seconds = index as f64 * f64::from(header.blocks) * 256.0
                / f64::from(header.sample_rate.max(1));
            json!({
                "frame": index,
                "offset": offset,
                "bytes": 0,
                "seconds": seconds,
                "syncframes": [],
            })
        });
        v["bytes"] = json!(v["bytes"].as_u64().unwrap_or(0) + header.frame_bytes as u64);
        if let Some(list) = v["syncframes"].as_array_mut() {
            list.push(describe(offset, bytes, header));
        }
        Ok(())
    });
    match walk {
        Err(e) if e.downcast_ref::<Stop>().is_some() => {}
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let Some(mut v) = found else {
        let frames = if started { seen + 1 } else { 0 };
        return Err(anyhow!(
            "the stream has {frames} frames; there is no frame {index}"
        ));
    };
    if json_out {
        if let Some(track) = crate::track_read() {
            v["track"] = track.to_json();
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print_text(&v);
    }
    Ok(())
}
