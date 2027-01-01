//! The three files of a DAMF set through the check of a master and the reader of its events: `oadec_fuzz::targets::master_damf` says what has to hold.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| oadec_fuzz::targets::master_damf(data));
