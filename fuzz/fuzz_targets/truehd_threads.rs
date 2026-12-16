//! A TrueHD stream decoded on one thread and on more: `oadec_fuzz::targets::truehd_threads` says what has to hold.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| oadec_fuzz::targets::truehd_threads(data));
