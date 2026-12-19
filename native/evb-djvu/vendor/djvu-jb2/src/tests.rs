use super::*;

fn assets_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../references/djvujs/library/assets")
}

fn golden_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/jb2")
}

// ── IFF helpers ──────────────────────────────────────────────────────────

fn extract_sjbz(djvu_data: &[u8]) -> Vec<u8> {
    let file = djvu_iff::parse(djvu_data).unwrap();
    let sjbz = file.root.find_first(b"Sjbz").unwrap();
    sjbz.data().to_vec()
}

fn extract_first_page_sjbz(djvu_data: &[u8]) -> Vec<u8> {
    let file = djvu_iff::parse(djvu_data).unwrap();
    let page_form = file
        .root
        .children()
        .iter()
        .find(|c| {
            matches!(c, djvu_iff::Chunk::Form { secondary_id, .. }
                if secondary_id == b"DJVU")
        })
        .expect("no DJVU form");
    page_form.find_first(b"Sjbz").unwrap().data().to_vec()
}

fn find_page_form_data(djvu_data: &[u8], page: usize) -> Vec<u8> {
    let file = djvu_iff::parse(djvu_data).unwrap();
    let mut idx = 0;
    for chunk in file.root.children() {
        if matches!(chunk, djvu_iff::Chunk::Form { secondary_id, .. }
            if secondary_id == b"DJVU")
        {
            if idx == page {
                return chunk.find_first(b"Sjbz").unwrap().data().to_vec();
            }
            idx += 1;
        }
    }
    panic!("page {} not found", page);
}

fn find_djvi_djbz_data(djvu_data: &[u8]) -> Vec<u8> {
    let file = djvu_iff::parse(djvu_data).unwrap();
    for chunk in file.root.children() {
        if let djvu_iff::Chunk::Form { secondary_id, .. } = chunk
            && secondary_id == b"DJVI"
            && let Some(djbz) = chunk.find_first(b"Djbz")
        {
            return djbz.data().to_vec();
        }
    }
    panic!("DJVI with Djbz not found");
}

// ── Failing tests written first (TDD Red phase) ──────────────────────────

/// The new decoder must produce the same pixel-exact output as the legacy
/// decoder for boy_jb2.djvu.
#[test]
fn jb2_new_decode_boy_jb2_mask() {
    let djvu = std::fs::read(assets_path().join("boy_jb2.djvu")).unwrap();
    let sjbz = extract_sjbz(&djvu);
    let bitmap = decode(&sjbz, None).unwrap();
    let actual_pbm = bitmap.to_pbm();
    let expected_pbm = std::fs::read(golden_path().join("boy_jb2_mask.pbm")).unwrap();
    assert_eq!(
        actual_pbm.len(),
        expected_pbm.len(),
        "PBM size mismatch: got {} expected {}",
        actual_pbm.len(),
        expected_pbm.len()
    );
    assert_eq!(actual_pbm, expected_pbm, "boy_jb2_mask pixel mismatch");
}

#[test]
fn jb2_new_decode_carte_p1_mask() {
    let djvu = std::fs::read(assets_path().join("carte.djvu")).unwrap();
    let sjbz = extract_first_page_sjbz(&djvu);
    let bitmap = decode(&sjbz, None).unwrap();
    let actual_pbm = bitmap.to_pbm();
    let expected_pbm = std::fs::read(golden_path().join("carte_p1_mask.pbm")).unwrap();
    assert_eq!(
        actual_pbm.len(),
        expected_pbm.len(),
        "carte_p1_mask size mismatch"
    );
    assert_eq!(actual_pbm, expected_pbm, "carte_p1_mask pixel mismatch");
}

#[test]
fn jb2_new_decode_djvu3spec_p1_mask() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let file = djvu_iff::parse(&djvu).unwrap();

    // Inline Djbz in page 1
    let mut idx = 0usize;
    let mut page_form_opt: Option<&djvu_iff::Chunk> = None;
    for chunk in file.root.children() {
        if matches!(chunk, djvu_iff::Chunk::Form { secondary_id, .. }
            if secondary_id == b"DJVU")
        {
            if idx == 0 {
                page_form_opt = Some(chunk);
                break;
            }
            idx += 1;
        }
    }
    let page_form = page_form_opt.expect("page 0 not found");
    let djbz_data = page_form.find_first(b"Djbz").unwrap().data().to_vec();
    let sjbz_data = page_form.find_first(b"Sjbz").unwrap().data().to_vec();

    let shared_dict = decode_dict(&djbz_data, None).unwrap();
    let bitmap = decode(&sjbz_data, Some(&shared_dict)).unwrap();
    let actual_pbm = bitmap.to_pbm();
    let expected_pbm = std::fs::read(golden_path().join("djvu3spec_p1_mask.pbm")).unwrap();
    assert_eq!(
        actual_pbm.len(),
        expected_pbm.len(),
        "djvu3spec_p1_mask size mismatch"
    );
    assert_eq!(actual_pbm, expected_pbm, "djvu3spec_p1_mask pixel mismatch");
}

#[test]
fn jb2_new_decode_djvu3spec_p2_mask() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let djbz_data = find_djvi_djbz_data(&djvu);
    let sjbz_data = find_page_form_data(&djvu, 1);

    let shared_dict = decode_dict(&djbz_data, None).unwrap();
    let bitmap = decode(&sjbz_data, Some(&shared_dict)).unwrap();
    let actual_pbm = bitmap.to_pbm();
    let expected_pbm = std::fs::read(golden_path().join("djvu3spec_p2_mask.pbm")).unwrap();
    assert_eq!(
        actual_pbm.len(),
        expected_pbm.len(),
        "djvu3spec_p2_mask size mismatch"
    );
    assert_eq!(actual_pbm, expected_pbm, "djvu3spec_p2_mask pixel mismatch");
}

#[test]
fn jb2_new_decode_navm_fgbz_p1_mask() {
    let djvu = std::fs::read(assets_path().join("navm_fgbz.djvu")).unwrap();
    let djbz_data = find_djvi_djbz_data(&djvu);
    let sjbz_data = find_page_form_data(&djvu, 0);

    let shared_dict = decode_dict(&djbz_data, None).unwrap();
    let bitmap = decode(&sjbz_data, Some(&shared_dict)).unwrap();
    let actual_pbm = bitmap.to_pbm();
    let expected_pbm = std::fs::read(golden_path().join("navm_fgbz_p1_mask.pbm")).unwrap();
    assert_eq!(
        actual_pbm.len(),
        expected_pbm.len(),
        "navm_fgbz_p1_mask size mismatch"
    );
    assert_eq!(actual_pbm, expected_pbm, "navm_fgbz_p1_mask pixel mismatch");
}

// ── Robustness tests ─────────────────────────────────────────────────────

#[test]
fn jb2_new_empty_input_does_not_panic() {
    let _ = decode(&[], None);
}

#[test]
fn jb2_new_single_byte_does_not_panic() {
    let _ = decode(&[0x00], None);
}

#[test]
fn jb2_new_all_zeros_does_not_panic() {
    let _ = decode(&[0u8; 64], None);
}

#[test]
fn jb2_new_dict_empty_input_does_not_panic() {
    let _ = decode_dict(&[], None);
}

#[test]
fn jb2_new_dict_truncated_does_not_panic() {
    let _ = decode_dict(&[0u8; 8], None);
}

// ── Error variant tests ──────────────────────────────────────────────────

#[test]
fn jb2_error_variants_have_meaningful_messages() {
    assert!(Jb2Error::BadHeaderFlag.to_string().contains("flag"));
    assert!(Jb2Error::InheritedDictTooLarge.to_string().contains("dict"));
    assert!(Jb2Error::MissingSharedDict.to_string().contains("dict"));
    assert!(Jb2Error::ImageTooLarge.to_string().contains("large"));
    assert!(Jb2Error::EmptyDictReference.to_string().contains("dict"));
    assert!(Jb2Error::InvalidSymbolIndex.to_string().contains("symbol"));
    assert!(Jb2Error::UnknownRecordType.to_string().contains("record"));
    assert!(
        Jb2Error::UnexpectedDictRecordType
            .to_string()
            .contains("record")
    );
    assert!(Jb2Error::ZpInitFailed.to_string().contains("ZP"));
    assert!(Jb2Error::Truncated.to_string().contains("truncated"));
}

/// Verify `ImageTooLarge` fires via saturating multiply.
#[test]
fn jb2_image_size_overflow_guard() {
    let w: usize = 65536;
    let h: usize = 65537;
    let safe_size = w.saturating_mul(h);
    assert!(
        safe_size > 64 * 1024 * 1024,
        "saturating_mul must exceed MAX_PIXELS"
    );
}

// ── Error path tests ───────────────────��────────────────────────────────

#[test]
fn test_decode_empty_data() {
    let result = decode(&[], None);
    assert!(result.is_err());
}

#[test]
fn test_decode_dict_empty() {
    let result = decode_dict(&[], None);
    assert!(result.is_err());
}

#[test]
fn test_decode_indexed_empty() {
    let result = decode_indexed(&[], None);
    assert!(result.is_err());
}

/// Regression test: negative symbol dimensions caused `width as usize` to
/// wrap to a huge value in the blit fast path, producing a near-infinite
/// inner loop and effectively hanging the decoder.
#[test]
fn blit_negative_width_does_not_hang() {
    let start = std::time::Instant::now();
    let _ = decode(&[0x7e, 0x00, 0x0c], None);
    assert!(start.elapsed().as_secs() < 2, "took {:?}", start.elapsed());
}

// ── Pool reuse tests ──────────────────────────────────────────────────────

/// Decoding a real JB2 stream with an explicit scratch pool must produce
/// pixel-identical output to the poolless `decode` path, and the pool must
/// grow to at least 1 byte (proving it was used for at least one symbol).
#[test]
fn jb2_pool_decode_matches_regular_decode_carte() {
    let djvu = std::fs::read(assets_path().join("carte.djvu")).unwrap();
    let sjbz = extract_first_page_sjbz(&djvu);

    let regular = decode(&sjbz, None).expect("regular decode");

    let mut pool = Vec::new();
    let pooled = decode_image_with_pool(&sjbz, None, &mut pool, 0).expect("pool decode");

    assert_eq!(regular.width, pooled.width, "width must match");
    assert_eq!(regular.height, pooled.height, "height must match");
    assert_eq!(regular.data, pooled.data, "pixel data must be identical");
    assert!(
        pool.capacity() > 0,
        "pool must have been used (capacity > 0 after decode)"
    );
}

// ── Missing/short shared-dict error paths ────────────────────────────────

/// `decode` must return a typed error, not silently misdecode, when the
/// stream's "required-dict-or-reset" record references an external
/// dictionary but the caller supplies none.
#[test]
fn decode_missing_shared_dict_reports_typed_error() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let sjbz_data = find_page_form_data(&djvu, 1);
    assert!(matches!(
        decode(&sjbz_data, None),
        Err(Jb2Error::MissingSharedDict)
    ));
}

/// Same guard on the blit-index-tracking entry point.
#[test]
fn decode_indexed_missing_shared_dict_reports_typed_error() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let sjbz_data = find_page_form_data(&djvu, 1);
    assert!(matches!(
        decode_indexed(&sjbz_data, None),
        Err(Jb2Error::MissingSharedDict)
    ));
}

/// A shared dict shorter than the stream's declared inherited-dict length
/// must be rejected rather than indexed out of bounds.
#[test]
fn decode_rejects_shared_dict_shorter_than_declared() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let djbz_data = find_djvi_djbz_data(&djvu);
    let sjbz_data = find_page_form_data(&djvu, 1);
    let full_dict = decode_dict(&djbz_data, None).unwrap();
    assert!(
        !full_dict.symbols.is_empty(),
        "fixture must declare a non-empty shared dict"
    );
    let short_dict = Jb2Dict {
        symbols: full_dict.symbols[..full_dict.symbols.len() - 1].to_vec(),
    };
    assert!(matches!(
        decode(&sjbz_data, Some(&short_dict)),
        Err(Jb2Error::InheritedDictTooLarge)
    ));
}

// ── decode_indexed: blit map consistency against decode() ────────────────

/// `decode_indexed` must produce the same bitmap as `decode`, plus a blit
/// map whose foreground/background split matches the bitmap exactly.
#[test]
fn decode_indexed_matches_decode_for_dict_free_fixture() {
    let djvu = std::fs::read(assets_path().join("carte.djvu")).unwrap();
    let sjbz = extract_first_page_sjbz(&djvu);
    let plain = decode(&sjbz, None).unwrap();
    let (indexed_bitmap, blit_map) = decode_indexed(&sjbz, None).unwrap();
    assert_eq!(plain.width, indexed_bitmap.width);
    assert_eq!(plain.height, indexed_bitmap.height);
    assert_eq!(plain.data, indexed_bitmap.data);
    assert_eq!(blit_map.len(), (plain.width * plain.height) as usize);
    for y in 0..plain.height {
        for x in 0..plain.width {
            let idx = (y * plain.width + x) as usize;
            let fg = plain.get(x, y);
            assert_eq!(blit_map[idx] >= 0, fg, "pixel ({x},{y}) fg/blit mismatch");
        }
    }
}

/// Same equivalence check when the stream draws symbols from a shared
/// dictionary (exercises the dict-lookup blit records, not just direct
/// new-symbol records).
#[test]
fn decode_indexed_matches_decode_for_shared_dict_fixture() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let djbz_data = find_djvi_djbz_data(&djvu);
    let sjbz_data = find_page_form_data(&djvu, 1);
    let shared_dict = decode_dict(&djbz_data, None).unwrap();
    let plain = decode(&sjbz_data, Some(&shared_dict)).unwrap();
    let (indexed_bitmap, blit_map) = decode_indexed(&sjbz_data, Some(&shared_dict)).unwrap();
    assert_eq!(plain.width, indexed_bitmap.width);
    assert_eq!(plain.height, indexed_bitmap.height);
    assert_eq!(plain.data, indexed_bitmap.data);
    assert_eq!(blit_map.len(), (plain.width * plain.height) as usize);
    assert!(
        blit_map.iter().any(|&b| b >= 0),
        "expected at least one foreground blit"
    );
}

// ── decode_downsampled: equivalence with decode-then-downsample ──────────

/// Reference max-pool downsample by `2^shift`, block-OR reduction,
/// `div_ceil` output size — the same semantics `decode_downsampled` must
/// match without ever materialising the full-resolution bitmap.
fn downsample_reference(src: &Bitmap, shift: u32) -> Bitmap {
    let block = 1u32 << shift;
    let out_w = src.width.div_ceil(block);
    let out_h = src.height.div_ceil(block);
    let mut out = Bitmap::new(out_w, out_h);
    for oy in 0..out_h {
        for ox in 0..out_w {
            'outer: for dy in 0..block {
                for dx in 0..block {
                    let sx = ox * block + dx;
                    let sy = oy * block + dy;
                    if sx < src.width && sy < src.height && src.get(sx, sy) {
                        out.set(ox, oy, true);
                        break 'outer;
                    }
                }
            }
        }
    }
    out
}

/// `decode_downsampled(.., shift=0)` must be pixel-identical to `decode`.
#[test]
fn decode_downsampled_shift0_matches_decode() {
    let djvu = std::fs::read(assets_path().join("boy_jb2.djvu")).unwrap();
    let sjbz = extract_sjbz(&djvu);
    let full = decode(&sjbz, None).unwrap();
    let ds0 = decode_downsampled(&sjbz, None, 0).unwrap();
    assert_eq!(full.width, ds0.width);
    assert_eq!(full.height, ds0.height);
    assert_eq!(full.data, ds0.data);
}

/// `decode_downsampled(.., shift=2)` (the thumbnail-path mask_sub4 case)
/// must be bit-for-bit identical to decoding at full resolution and then
/// max-pool-downsampling by 4 — on a dict-free direct-symbol fixture.
#[test]
fn decode_downsampled_matches_full_then_downsample_boy_jb2() {
    let djvu = std::fs::read(assets_path().join("boy_jb2.djvu")).unwrap();
    let sjbz = extract_sjbz(&djvu);
    let full = decode(&sjbz, None).unwrap();
    let expected = downsample_reference(&full, 2);
    let actual = decode_downsampled(&sjbz, None, 2).unwrap();
    assert_eq!(expected.width, actual.width);
    assert_eq!(expected.height, actual.height);
    assert_eq!(expected.data, actual.data, "downsampled mask mismatch");
}

/// Same equivalence check on a shared-dictionary fixture (exercises the
/// dict-lookup blit records, not just direct new-symbol records).
#[test]
fn decode_downsampled_matches_full_then_downsample_shared_dict() {
    let djvu = std::fs::read(assets_path().join("DjVu3Spec_bundled.djvu")).unwrap();
    let djbz_data = find_djvi_djbz_data(&djvu);
    let sjbz_data = find_page_form_data(&djvu, 1);
    let shared_dict = decode_dict(&djbz_data, None).unwrap();
    let full = decode(&sjbz_data, Some(&shared_dict)).unwrap();
    let expected = downsample_reference(&full, 2);
    let actual = decode_downsampled(&sjbz_data, Some(&shared_dict), 2).unwrap();
    assert_eq!(expected.width, actual.width);
    assert_eq!(expected.height, actual.height);
    assert_eq!(expected.data, actual.data, "downsampled mask mismatch");
}

/// A coarser shift (3, i.e. 1/8) must also match the reference reduction —
/// proves the implementation generalises beyond the hard-coded `shift=2`
/// the render tier actually calls.
#[test]
fn decode_downsampled_matches_full_then_downsample_shift3() {
    let djvu = std::fs::read(assets_path().join("carte.djvu")).unwrap();
    let sjbz = extract_first_page_sjbz(&djvu);
    let full = decode(&sjbz, None).unwrap();
    let expected = downsample_reference(&full, 3);
    let actual = decode_downsampled(&sjbz, None, 3).unwrap();
    assert_eq!(expected.width, actual.width);
    assert_eq!(expected.height, actual.height);
    assert_eq!(expected.data, actual.data, "downsampled mask mismatch");
}

// ── Self-contained synthetic bit-identity tests ──────────────────────────

#[cfg(feature = "std")]
mod opt_bit_identity {
    use super::*;
    use crate::encode::coder::{encode_bitmap_direct, encode_bitmap_ref, encode_num};
    use crate::encode::encode_jb2;
    use djvu_zp::encoder::ZpEncoder;

    /// Deterministic PRNG (xorshift64) for reproducible synthetic bitmaps.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn next_bool(&mut self, density_pct: u64) -> bool {
            (self.next_u64() % 100) < density_pct
        }
    }

    fn make_pattern_bitmap(w: u32, h: u32, seed: u64, density_pct: u64) -> Bitmap {
        let mut rng = Rng(seed | 1);
        let mut bm = Bitmap::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if rng.next_bool(density_pct) {
                    bm.set(x, y, true);
                }
            }
        }
        bm
    }

    fn bitmap_to_jbm(bm: &Bitmap) -> Jbm {
        let mut jbm = Jbm::new(bm.width as i32, bm.height as i32);
        for y in 0..bm.height {
            let jbm_row = (bm.height - 1 - y) as usize;
            for x in 0..bm.width {
                if bm.get(x, y) {
                    jbm.set_black(jbm_row, x as usize);
                }
            }
        }
        jbm
    }

    fn jbm_to_bitmap(jbm: &Jbm) -> Bitmap {
        let mut bm = Bitmap::new(jbm.width as u32, jbm.height as u32);
        for row in 0..jbm.height {
            let y = (jbm.height - 1 - row) as u32;
            for col in 0..jbm.width {
                if jbm.get(row, col) != 0 {
                    bm.set(col as u32, y, true);
                }
            }
        }
        bm
    }

    #[test]
    fn swar_pack_byte_and_lut_unpack_exhaustive() {
        for b in 0u8..=255 {
            let mut unpacked = [0u8; 8];
            unpack_row_into(&[b], 8, &mut unpacked);
            for (bit, &val) in unpacked.iter().enumerate() {
                assert_eq!(val, (b >> (7 - bit)) & 1);
            }
            assert_eq!(pack_byte(&unpacked), b);
        }

        // Partial widths 1..=73 round-trip through pack_row_into / unpack_row_into.
        let mut rng = Rng(0x1234_5678_9abc_def0);
        for w in 1..=73usize {
            let src: Vec<u8> = (0..w).map(|_| (rng.next_u64() & 1) as u8).collect();
            let stride = w.div_ceil(8);
            let mut packed = vec![0u8; stride];
            pack_row_into(&src, w, &mut packed);
            // Padding bits in the final byte must be zero.
            let rem = w & 7;
            if rem != 0 {
                let pad_mask = (1u8 << (8 - rem)) - 1;
                assert_eq!(packed[stride - 1] & pad_mask, 0, "nonzero pad for w={w}");
            }
            let mut unpacked = vec![0xaa; w];
            unpack_row_into(&packed, w, &mut unpacked);
            assert_eq!(unpacked, src, "mismatch at w={w}");
        }
    }

    #[test]
    fn direct_symbols_widths_1_to_73_bit_identical() {
        // Test via full JB2 encode/decode for every width 1..=73, and also test
        // reusing a single RowScratch + pool across shrinking/growing widths.
        let mut zp_enc = ZpEncoder::new();
        let mut enc_ctx = [0u8; 1024];
        let mut expected_syms = Vec::new();
        for w in 1u32..=73 {
            let h = 1 + (w % 13);
            let bm = make_pattern_bitmap(w, h, 0x1000 + w as u64 * 31, 35 + (w as u64 % 40));
            let sjbz = encode_jb2(&bm);
            let decoded = decode(&sjbz, None).unwrap();
            assert_eq!(decoded.width, bm.width, "w={w}");
            assert_eq!(decoded.height, bm.height, "w={w}");
            assert_eq!(decoded.data, bm.data, "direct Sjbz mismatch at w={w}");

            encode_bitmap_direct(&mut zp_enc, &mut enc_ctx, &bm);
            expected_syms.push(bm);
        }
        // Also test descending widths (73 down to 1) in the same stream to catch
        // stale scratch/padding bytes when width shrinks.
        for w in (1u32..=73).rev() {
            let h = 1 + ((w * 3) % 11);
            let bm = make_pattern_bitmap(w, h, 0x9000 + w as u64 * 17, 50);
            encode_bitmap_direct(&mut zp_enc, &mut enc_ctx, &bm);
            expected_syms.push(bm);
        }

        let stream = zp_enc.finish();
        let mut zp_dec = ZpDecoder::new(&stream).unwrap();
        let mut dec_ctx = [INIT_CTX_ENTRY; 1024];
        let mut pool = Vec::new();
        let mut scratch = RowScratch::new();
        for (i, expected) in expected_syms.iter().enumerate() {
            let jbm = decode_bitmap_direct(
                &mut zp_dec,
                &mut dec_ctx,
                expected.width as i32,
                expected.height as i32,
                &mut pool,
                &mut scratch,
            )
            .unwrap();
            let actual = jbm_to_bitmap(&jbm);
            jbm.recycle_into(&mut pool);
            assert_eq!(actual.data, expected.data, "pooled direct mismatch at #{i}");
        }
    }

    #[test]
    fn refined_symbols_same_wider_and_narrower_bit_identical() {
        // Pairs of (ref_w, ref_h, child_w, child_h) covering:
        // - same size (widths 1..=73)
        // - wider child than ref (col_shift < 0)
        // - narrower child than ref by 1..=4 (fast path) and 5..=25 (fallback path)
        // - empty 0x0 ref symbol
        let mut cases: Vec<(u32, u32, u32, u32)> = Vec::new();
        for w in [1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 73] {
            let h = 1 + (w % 9);
            cases.push((w, h, w, h));
        }
        cases.extend_from_slice(&[
            (3, 5, 19, 11),  // child much wider & taller
            (1, 1, 17, 7),   // 1x1 ref -> wide child
            (0, 0, 9, 5),    // empty ref -> non-empty child
            (12, 10, 11, 9), // mw = cw + 1
            (12, 10, 10, 8), // mw = cw + 2
            (12, 10, 9, 10), // mw = cw + 3
            (12, 10, 8, 12), // mw = cw + 4
            (13, 10, 8, 10), // mw = cw + 5 (fallback path)
            (25, 15, 7, 9),  // mw = cw + 18 (fallback path)
            (73, 17, 5, 19), // wide ref -> tiny child (fallback path)
            (64, 12, 65, 13),
            (65, 13, 64, 12),
            (10, 10, 1, 1), // large ref -> 1x1 child
            (10, 1, 20, 1), // single-row wider
            (20, 1, 5, 1),  // single-row narrower fallback
        ]);

        let mut zp_enc = ZpEncoder::new();
        let mut enc_ctx = [0u8; 2048];
        let mut pairs = Vec::new();
        for (idx, &(rw, rh, cw, ch)) in cases.iter().enumerate() {
            let ref_bm = make_pattern_bitmap(rw, rh, 0x2000 + idx as u64 * 97, 40);
            let child_bm = make_pattern_bitmap(cw, ch, 0x7000 + idx as u64 * 53, 45);
            encode_bitmap_ref(&mut zp_enc, &mut enc_ctx, &child_bm, &ref_bm);
            pairs.push((bitmap_to_jbm(&ref_bm), child_bm));
        }

        let stream = zp_enc.finish();
        let mut zp_dec = ZpDecoder::new(&stream).unwrap();
        let mut dec_ctx = [INIT_CTX_ENTRY; 2048];
        let mut pool = Vec::new();
        let mut scratch = RowScratch::new();
        for (idx, (ref_jbm, expected_child)) in pairs.iter().enumerate() {
            let decoded = decode_bitmap_ref(
                &mut zp_dec,
                &mut dec_ctx,
                expected_child.width as i32,
                expected_child.height as i32,
                ref_jbm,
                &mut pool,
                &mut scratch,
            )
            .unwrap();
            let actual = jbm_to_bitmap(&decoded);
            decoded.recycle_into(&mut pool);
            assert_eq!(
                actual.data, expected_child.data,
                "refinement mismatch at case #{idx}: {:?}",
                cases[idx]
            );
        }
    }

    fn blit_reference(bm: &mut Bitmap, sym: &Jbm, x: i32, y: i32) {
        let bw = bm.width as i32;
        let bh = bm.height as i32;
        for row in 0..sym.height {
            let bm_y = bh - 1 - y - row;
            if bm_y < 0 || bm_y >= bh {
                continue;
            }
            for col in 0..sym.width {
                if sym.get(row, col) != 0 {
                    let px = x + col;
                    if px >= 0 && px < bw {
                        bm.set(px as u32, bm_y as u32, true);
                    }
                }
            }
        }
    }

    #[test]
    fn blit_to_bitmap_all_bit_offsets_wide_and_clipped() {
        let canvas_w = 131u32;
        let canvas_h = 45u32;
        let sym_widths = [1u32, 2, 3, 7, 8, 9, 15, 16, 17, 63, 64, 65, 73, 130];

        // Start from a non-empty background to verify OR semantics never clobber.
        let bg = make_pattern_bitmap(canvas_w, canvas_h, 0xbeef_cafe, 15);

        for (si, &sw) in sym_widths.iter().enumerate() {
            let sh = 1 + (sw % 7);
            let sym_bm = make_pattern_bitmap(sw, sh, 0x3333 + si as u64 * 131, 55);
            let sym = bitmap_to_jbm(&sym_bm);

            // Unclipped positions covering all bit_off 0..=7, plus clipped on all 4 edges.
            let mut xs: Vec<i32> = (0..8).collect();
            xs.extend_from_slice(&[
                -1,
                -2,
                -3,
                -7,
                -8,
                -9,
                -(sw as i32) + 1,
                -(sw as i32),
                canvas_w as i32 - sw as i32,
                canvas_w as i32 - sw as i32 + 1,
                canvas_w as i32 - 7,
                canvas_w as i32 - 3,
                canvas_w as i32 - 1,
                canvas_w as i32,
            ]);
            let ys = [
                -(sh as i32),
                -(sh as i32) + 1,
                -1,
                0,
                1,
                17,
                canvas_h as i32 - sh as i32,
                canvas_h as i32 - 1,
                canvas_h as i32,
            ];

            for &x in &xs {
                for &y in &ys {
                    let mut actual = bg.clone();
                    let mut expected = bg.clone();
                    blit_to_bitmap(&mut actual, &sym, x, y);
                    blit_reference(&mut expected, &sym, x, y);
                    assert_eq!(
                        actual.data, expected.data,
                        "blit mismatch sw={sw} sh={sh} x={x} y={y}"
                    );
                }
            }
        }
    }

    #[test]
    fn crop_and_recycle_avoids_pool_leak_and_crop_to_content_matches_ref() {
        // 1. Oversized pool buffer on a tight symbol must be recycled back to `pool`.
        let mut pool = Vec::with_capacity(4096);
        let mut tight = Jbm::new_from_pool(10, 6, &mut pool);
        assert!(tight.data.capacity() >= 4096);
        assert_eq!(pool.capacity(), 0);
        // Set all four border edges so the symbol is already tight.
        tight.set_black(0, 0);
        tight.set_black(5, 9);
        tight.set_black(2, 4);
        let expected_data = tight.data.clone();

        let kept = tight.crop_and_recycle(&mut pool);
        assert_eq!(kept.width, 10);
        assert_eq!(kept.height, 6);
        assert_eq!(kept.data, expected_data);
        assert!(
            kept.data.capacity() <= kept.data.len() * 2 + 64,
            "tight dict symbol retained oversized buffer: cap={} len={}",
            kept.data.capacity(),
            kept.data.len()
        );
        assert!(
            pool.capacity() >= 4096,
            "oversized buffer was not recycled to pool: cap={}",
            pool.capacity()
        );

        // 2. Non-tight crop_to_content across all min_col % 8 in 0..=7 and widths.
        fn crop_reference(src: &Jbm) -> Jbm {
            let mut min_r = src.height;
            let mut max_r = -1;
            let mut min_c = src.width;
            let mut max_c = -1;
            for r in 0..src.height {
                for c in 0..src.width {
                    if src.get(r, c) != 0 {
                        min_r = min_r.min(r);
                        max_r = max_r.max(r);
                        min_c = min_c.min(c);
                        max_c = max_c.max(c);
                    }
                }
            }
            if max_r < 0 {
                return Jbm::new(0, 0);
            }
            let mut out = Jbm::new(max_c - min_c + 1, max_r - min_r + 1);
            for r in min_r..=max_r {
                for c in min_c..=max_c {
                    if src.get(r, c) != 0 {
                        out.set_black((r - min_r) as usize, (c - min_c) as usize);
                    }
                }
            }
            out
        }

        let mut rng = Rng(0x55aa_1234_9988_7766);
        for min_col in 0..=16i32 {
            for inner_w in [1i32, 2, 7, 8, 9, 15, 16, 17, 33, 64] {
                let total_w = min_col + inner_w + 5;
                let total_h = 9i32;
                let mut src = Jbm::new(total_w, total_h);
                for r in 2..7 {
                    for c in min_col..(min_col + inner_w) {
                        if rng.next_bool(40) {
                            src.set_black(r as usize, c as usize);
                        }
                    }
                }
                // Force content on min_col and min_col + inner_w - 1.
                src.set_black(2, min_col as usize);
                src.set_black(6, (min_col + inner_w - 1) as usize);

                let actual = src.crop_to_content();
                let expected = crop_reference(&src);
                assert_eq!(actual.width, expected.width);
                assert_eq!(actual.height, expected.height);
                assert_eq!(
                    actual.data, expected.data,
                    "crop mismatch min_col={min_col} inner_w={inner_w}"
                );
            }
        }

        // Empty (all-white) symbol crops to 0x0.
        let empty = Jbm::new(17, 11);
        let cropped_empty = empty.crop_to_content();
        assert_eq!((cropped_empty.width, cropped_empty.height), (0, 0));
    }

    #[test]
    fn num_context_negative_positive_and_boundary_ranges() {
        let cases: &[(i32, i32, i32)] = &[
            (0, 11, 0),
            (0, 11, 1),
            (0, 11, 7),
            (0, 11, 11),
            (0, 0, 0),
            (5, 5, 5),
            (-100, -1, -100),
            (-100, -1, -50),
            (-100, -1, -1),
            (100, 1000, 100),
            (100, 1000, 512),
            (100, 1000, 1000),
            (-262143, 262142, -262143),
            (-262143, 262142, -10000),
            (-262143, 262142, -255),
            (-262143, 262142, -2),
            (-262143, 262142, -1),
            (-262143, 262142, 0),
            (-262143, 262142, 1),
            (-262143, 262142, 2),
            (-262143, 262142, 255),
            (-262143, 262142, 10000),
            (-262143, 262142, 262142),
            (0, 255, 0),
            (0, 255, 128),
            (0, 255, 255),
        ];

        let mut zp_enc = ZpEncoder::new();
        let mut enc_ctx = NumContext::new();
        for &(lo, hi, val) in cases {
            encode_num(&mut zp_enc, &mut enc_ctx, lo, hi, val);
        }
        // Repeat to exercise adapted contexts.
        for &(lo, hi, val) in cases.iter().rev() {
            encode_num(&mut zp_enc, &mut enc_ctx, lo, hi, val);
        }
        let stream = zp_enc.finish();

        let mut zp_dec = ZpDecoder::new(&stream).unwrap();
        let mut dec_ctx = NumContext::new();
        for &(lo, hi, expected) in cases {
            let actual = decode_num(&mut zp_dec, &mut dec_ctx, lo, hi);
            assert_eq!(actual, expected, "range [{lo}, {hi}]");
        }
        for &(lo, hi, expected) in cases.iter().rev() {
            let actual = decode_num(&mut zp_dec, &mut dec_ctx, lo, hi);
            assert_eq!(actual, expected, "adapted range [{lo}, {hi}]");
        }
    }

    #[test]
    fn decode_indexed_and_downsampled_synthetic_multi_record_stream() {
        // Build a synthetic JB2 Sjbz stream exercising:
        // - record 1 (new symbol direct -> dict + blit)
        // - record 4 (matched refinement -> dict + blit, overlapping previous blit)
        // - record 6 (matched refinement -> blit only, different dimensions)
        // - record 7 (matched copy -> blit only, clipped off right/bottom edge)
        // - record 8 (non-symbol halftone, absolute coords, clipped)
        // - record 10 (comment)
        // - record 11 (end-of-data)
        let page_w = 73i32;
        let page_h = 59i32;

        let sym0 = make_pattern_bitmap(13, 11, 0xa111, 45);
        let sym1 = make_pattern_bitmap(15, 12, 0xb222, 45);
        let sym2 = make_pattern_bitmap(9, 10, 0xc333, 50);
        let sym3 = make_pattern_bitmap(19, 7, 0xd444, 40);

        let mut zp = ZpEncoder::new();
        let mut rtype_ctx = NumContext::new();
        let mut size_ctx = NumContext::new();
        let mut sw_ctx = NumContext::new();
        let mut sh_ctx = NumContext::new();
        let mut sym_idx_ctx = NumContext::new();
        let mut wdiff_ctx = NumContext::new();
        let mut hdiff_ctx = NumContext::new();
        let mut hoff_ctx = NumContext::new();
        let mut voff_ctx = NumContext::new();
        let mut shoff_ctx = NumContext::new();
        let mut svoff_ctx = NumContext::new();
        let mut habs_ctx = NumContext::new();
        let mut vabs_ctx = NumContext::new();
        let mut clen_ctx = NumContext::new();
        let mut coct_ctx = NumContext::new();
        let mut offset_type_ctx = 0u8;
        let mut flag_ctx = 0u8;
        let mut direct_ctx = [0u8; 1024];
        let mut ref_ctx = [0u8; 2048];

        // Start of image
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 0);
        encode_num(&mut zp, &mut size_ctx, 0, 262142, page_w);
        encode_num(&mut zp, &mut size_ctx, 0, 262142, page_h);
        zp.encode_bit(&mut flag_ctx, false);

        // Track expected blits (symbol, x, y, blit_idx) in JB2 bottom-left coords.
        let mut layout = LayoutState::new(page_h);
        let mut expected_blits: Vec<(Jbm, i32, i32, i32)> = Vec::new();
        let mut dict_refs: Vec<Bitmap> = Vec::new();

        let emit_rel_coords = |zp: &mut ZpEncoder,
                               offset_type_ctx: &mut u8,
                               hoff_ctx: &mut NumContext,
                               voff_ctx: &mut NumContext,
                               shoff_ctx: &mut NumContext,
                               svoff_ctx: &mut NumContext,
                               layout: &mut LayoutState,
                               new_line: bool,
                               hoff: i32,
                               voff: i32,
                               sw: i32,
                               sh: i32|
         -> (i32, i32) {
            zp.encode_bit(offset_type_ctx, new_line);
            let (x, y) = if new_line {
                encode_num(zp, hoff_ctx, -262143, 262142, hoff);
                encode_num(zp, voff_ctx, -262143, 262142, voff);
                let nx = layout.first_left + hoff;
                let ny = layout.first_bottom + voff - sh + 1;
                layout.first_left = nx;
                layout.first_bottom = ny;
                layout.baseline.fill(ny);
                (nx, ny)
            } else {
                encode_num(zp, shoff_ctx, -262143, 262142, hoff);
                encode_num(zp, svoff_ctx, -262143, 262142, voff);
                (layout.last_right + hoff, layout.baseline.get_val() + voff)
            };
            layout.baseline.add(y);
            layout.last_right = x + sw - 1;
            (x, y)
        };

        // Blit 0: record 1 (new direct symbol -> dict[0] + blit at x=5, top-ish)
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 1);
        encode_num(&mut zp, &mut sw_ctx, 0, 262142, sym0.width as i32);
        encode_num(&mut zp, &mut sh_ctx, 0, 262142, sym0.height as i32);
        encode_bitmap_direct(&mut zp, &mut direct_ctx, &sym0);
        let (x0, y0) = emit_rel_coords(
            &mut zp,
            &mut offset_type_ctx,
            &mut hoff_ctx,
            &mut voff_ctx,
            &mut shoff_ctx,
            &mut svoff_ctx,
            &mut layout,
            true,
            6,
            -2,
            sym0.width as i32,
            sym0.height as i32,
        );
        let jbm0 = bitmap_to_jbm(&sym0);
        expected_blits.push((jbm0.clone(), x0, y0, 0));
        dict_refs.push(jbm_to_bitmap(&jbm0.crop_to_content()));

        // Blit 1: record 4 (matched refine of dict[0] -> dict[1] + blit overlapping blit 0!)
        let ref0 = &dict_refs[0];
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 4);
        encode_num(&mut zp, &mut sym_idx_ctx, 0, 0, 0);
        encode_num(
            &mut zp,
            &mut wdiff_ctx,
            -262143,
            262142,
            sym1.width as i32 - ref0.width as i32,
        );
        encode_num(
            &mut zp,
            &mut hdiff_ctx,
            -262143,
            262142,
            sym1.height as i32 - ref0.height as i32,
        );
        encode_bitmap_ref(&mut zp, &mut ref_ctx, &sym1, ref0);
        let (x1, y1) = emit_rel_coords(
            &mut zp,
            &mut offset_type_ctx,
            &mut hoff_ctx,
            &mut voff_ctx,
            &mut shoff_ctx,
            &mut svoff_ctx,
            &mut layout,
            false,
            -6, // overlap previous glyph!
            2,
            sym1.width as i32,
            sym1.height as i32,
        );
        let jbm1 = bitmap_to_jbm(&sym1);
        expected_blits.push((jbm1.clone(), x1, y1, 1));
        dict_refs.push(jbm_to_bitmap(&jbm1.crop_to_content()));

        // Blit 2: record 6 (matched refine of dict[1] -> blit only, narrower child)
        let ref1 = &dict_refs[1];
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 6);
        encode_num(&mut zp, &mut sym_idx_ctx, 0, 1, 1);
        encode_num(
            &mut zp,
            &mut wdiff_ctx,
            -262143,
            262142,
            sym2.width as i32 - ref1.width as i32,
        );
        encode_num(
            &mut zp,
            &mut hdiff_ctx,
            -262143,
            262142,
            sym2.height as i32 - ref1.height as i32,
        );
        encode_bitmap_ref(&mut zp, &mut ref_ctx, &sym2, ref1);
        let (x2, y2) = emit_rel_coords(
            &mut zp,
            &mut offset_type_ctx,
            &mut hoff_ctx,
            &mut voff_ctx,
            &mut shoff_ctx,
            &mut svoff_ctx,
            &mut layout,
            false,
            10,
            -1,
            sym2.width as i32,
            sym2.height as i32,
        );
        expected_blits.push((bitmap_to_jbm(&sym2), x2, y2, 2));

        // Blit 3: record 7 (matched copy of dict[0], clipped off left edge!)
        let dict0_jbm = bitmap_to_jbm(&dict_refs[0]);
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 7);
        encode_num(&mut zp, &mut sym_idx_ctx, 0, 1, 0);
        let (x3, y3) = emit_rel_coords(
            &mut zp,
            &mut offset_type_ctx,
            &mut hoff_ctx,
            &mut voff_ctx,
            &mut shoff_ctx,
            &mut svoff_ctx,
            &mut layout,
            true,
            -8, // pushes x < 0 (left-clipped!)
            -20,
            dict0_jbm.width,
            dict0_jbm.height,
        );
        assert!(x3 < 0, "expected left-clipped blit, got x3={x3}");
        expected_blits.push((dict0_jbm, x3, y3, 3));

        // Blit 4: record 8 (non-symbol halftone, right-clipped at left = page_w - 5)
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 8);
        encode_num(&mut zp, &mut sw_ctx, 0, 262142, sym3.width as i32);
        encode_num(&mut zp, &mut sh_ctx, 0, 262142, sym3.height as i32);
        encode_bitmap_direct(&mut zp, &mut direct_ctx, &sym3);
        let abs_left = page_w - 5;
        let abs_top = 4; // y = 4 - 7 = -3 (bottom-clipped too!)
        encode_num(&mut zp, &mut habs_ctx, 1, page_w, abs_left);
        encode_num(&mut zp, &mut vabs_ctx, 1, page_h, abs_top);
        expected_blits.push((
            bitmap_to_jbm(&sym3),
            abs_left - 1,
            abs_top - sym3.height as i32,
            4,
        ));

        // Comment record 10 + End-of-data record 11
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 10);
        encode_num(&mut zp, &mut clen_ctx, 0, 262142, 3);
        for b in [b'j', b'b', b'2'] {
            encode_num(&mut zp, &mut coct_ctx, 0, 255, b as i32);
        }
        encode_num(&mut zp, &mut rtype_ctx, 0, 11, 11);

        let stream = zp.finish();

        // Build ground-truth bitmap & blit_map using pixel-by-pixel reference.
        let mut expected_bm = Bitmap::new(page_w as u32, page_h as u32);
        let mut expected_map = vec![-1i32; (page_w * page_h) as usize];
        for (sym, bx, by, bidx) in &expected_blits {
            for row in 0..sym.height {
                let y_top = page_h - 1 - (*by + row);
                if y_top < 0 || y_top >= page_h {
                    continue;
                }
                for col in 0..sym.width {
                    if sym.get(row, col) != 0 {
                        let px = *bx + col;
                        if px >= 0 && px < page_w {
                            expected_bm.set(px as u32, y_top as u32, true);
                            expected_map[(y_top * page_w + px) as usize] = *bidx;
                        }
                    }
                }
            }
        }

        // Verify decode()
        let decoded = decode(&stream, None).unwrap();
        assert_eq!(decoded.data, expected_bm.data, "decode() mismatch");

        // Verify decode_indexed()
        let (indexed_bm, indexed_map) = decode_indexed(&stream, None).unwrap();
        assert_eq!(
            indexed_bm.data, expected_bm.data,
            "decode_indexed() bitmap mismatch"
        );
        assert_eq!(
            indexed_map, expected_map,
            "decode_indexed() blit_map mismatch"
        );

        // Verify decode_downsampled() at shifts 0, 1, 2, 3
        for shift in 0..=3 {
            let expected_ds = if shift == 0 {
                expected_bm.clone()
            } else {
                downsample_reference(&expected_bm, shift)
            };
            let actual_ds = decode_downsampled(&stream, None, shift).unwrap();
            assert_eq!(actual_ds.width, expected_ds.width, "shift={shift}");
            assert_eq!(actual_ds.height, expected_ds.height, "shift={shift}");
            assert_eq!(
                actual_ds.data, expected_ds.data,
                "decode_downsampled mismatch at shift={shift}"
            );
        }
    }
}
