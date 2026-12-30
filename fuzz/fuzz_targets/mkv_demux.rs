//! A Matroska file, read as a pipe and as a file that seeks: `oadec_fuzz::targets::mkv_demux` says what has to hold.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| oadec_fuzz::targets::mkv_demux(data));
