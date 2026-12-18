#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = evb_djvu::Document::open(data);
});
