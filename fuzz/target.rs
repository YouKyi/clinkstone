//! All targets share this file: each one takes the name of its binary.
#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    lvrs_fuzz::guard(|| lvrs_fuzz::run(env!("CARGO_BIN_NAME"), data))
});
