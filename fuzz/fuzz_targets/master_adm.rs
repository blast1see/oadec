//! An ADM BWF file through the check of a master: `oadec_fuzz::targets::master_adm` says what has to hold.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| oadec_fuzz::targets::master_adm(data));
