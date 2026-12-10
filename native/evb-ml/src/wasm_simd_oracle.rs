#[cfg(not(target_feature = "simd128"))]
compile_error!(
    "evb-ml feature `wasm-simd-oracle` on `wasm32-unknown-unknown` requires `-C target-feature=+simd128`"
);

#[cfg(target_feature = "simd128")]
#[no_mangle]
pub extern "C" fn evb_ml_simd_parity() -> i32 {
    match crate::verify_simd_oracle() {
        Ok(()) => 0,
        Err((case_id, index)) => {
            debug_assert!((1..=0x7FFF).contains(&case_id));
            let low = (index + 1).min(0xFFFF) as u32;
            (((case_id as u32) << 16) | low) as i32
        }
    }
}
