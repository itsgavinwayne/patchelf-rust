//! Coverage-guided fuzzing of the read path: parse() consumes untrusted bytes
//! and must fail gracefully, never panic. Whatever parses is run through
//! verify and finalize to catch panics on the write path too.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(mut img) = patchelf_rust::parser::parse(data) {
        let _ = patchelf_rust::verify::run(&img, data.len() as u64);
        let _ =
            patchelf_rust::layout::finalize(&mut img, data, None, false, false, &mut Vec::new());
    }
});
