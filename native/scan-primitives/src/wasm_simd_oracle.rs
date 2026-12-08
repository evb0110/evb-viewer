#[cfg(not(target_feature = "simd128"))]
compile_error!(
    "scan-primitives feature `wasm-simd-oracle` on `wasm32-unknown-unknown` requires `-C target-feature=+simd128`"
);

#[cfg(target_feature = "simd128")]
fn encode_oracle_result(result: Result<(), (usize, usize)>) -> i32 {
    match result {
        Ok(()) => 0,
        Err((case_id, index)) => {
            debug_assert!((1..=0x7FFF).contains(&case_id));
            let low = (index + 1).min(0xFFFF) as u32;
            (((case_id as u32) << 16) | low) as i32
        }
    }
}

#[cfg(target_feature = "simd128")]
#[no_mangle]
pub extern "C" fn evb_scan_simd_distance() -> i32 {
    encode_oracle_result(crate::distance::verify_simd_oracle())
}

#[cfg(target_feature = "simd128")]
#[no_mangle]
pub extern "C" fn evb_scan_simd_morphology() -> i32 {
    encode_oracle_result(crate::morphology::verify_simd_oracle())
}

#[cfg(target_feature = "simd128")]
#[no_mangle]
pub extern "C" fn evb_scan_simd_background() -> i32 {
    encode_oracle_result(crate::background::verify_simd_oracle())
}
