#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = hlx_ps::convert(data, &hlx_ps::NoFonts);
});
