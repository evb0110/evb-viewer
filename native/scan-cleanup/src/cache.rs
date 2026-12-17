use crate::{calibration::CalibrationConfig, CleanupOptions};
use serde::Serialize;
use std::{
    any::Any,
    collections::{BTreeMap, HashMap},
    mem::size_of,
    sync::{Arc, Mutex},
};
#[cfg(test)]
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(crate) const DEFAULT_CACHE_BUDGET_BYTES: usize = 256 * 1024 * 1024;

#[cfg(any(test, feature = "wasm-exports"))]
const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

#[cfg(any(test, feature = "wasm-exports"))]
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Self-contained FIPS 180-4 SHA-256 hasher for content-addressing in-memory
/// request rasters without adding external crate dependencies.
#[cfg(any(test, feature = "wasm-exports"))]
pub(crate) struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

#[cfg(any(test, feature = "wasm-exports"))]
impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: SHA256_H0,
            buffer: [0; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().expect("64-byte SHA-256 block");
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub(crate) fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut digest = [0u8; 32];
        for (chunk, word) in digest.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (slot, chunk) in w[..16].iter_mut().zip(block.chunks_exact(4)) {
            *slot = u32::from_be_bytes(chunk.try_into().expect("4-byte SHA-256 word"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum SourceIdentity {
    #[cfg(test)]
    File {
        path: PathBuf,
        file_size: u64,
        modified_nanos: i128,
    },
    InMemory,
    #[cfg(any(test, feature = "wasm-exports"))]
    ContentDigest {
        digest: [u8; 32],
        total_bytes: u64,
    },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SourceFingerprint {
    identity: SourceIdentity,
    page_index: usize,
}

impl SourceFingerprint {
    #[cfg(test)]
    pub(crate) fn from_path(path: &Path, page_index: usize) -> Result<Self, std::io::Error> {
        let metadata = fs::metadata(path)?;
        let modified = metadata.modified()?;
        let modified_nanos = match modified.duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos().min(i128::MAX as u128) as i128,
            Err(error) => -(error.duration().as_nanos().min(i128::MAX as u128) as i128),
        };
        Ok(Self {
            identity: SourceIdentity::File {
                path: path.to_path_buf(),
                file_size: metadata.len(),
                modified_nanos,
            },
            page_index,
        })
    }

    /// A raster the caller handed over in memory. Its cache lives for one
    /// request, so the page index alone tells its entries apart.
    pub(crate) fn in_memory(page_index: usize) -> Self {
        Self {
            identity: SourceIdentity::InMemory,
            page_index,
        }
    }

    /// A content-addressed in-memory raster set whose SHA-256 digest and total
    /// byte length uniquely identify the request inputs across warm calls.
    #[cfg(any(test, feature = "wasm-exports"))]
    pub(crate) fn from_content_digest(
        page_index: usize,
        content_digest: [u8; 32],
        total_bytes: u64,
    ) -> Self {
        Self {
            identity: SourceIdentity::ContentDigest {
                digest: content_digest,
                total_bytes,
            },
            page_index,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CacheStage {
    DecodedGray,
    DecodedColor,
    Analysis,
    Split,
    Deskew,
    Content,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct StageCacheKey {
    source: SourceFingerprint,
    stage: CacheStage,
    options: Vec<u8>,
}

fn serialized(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("cache key serialization uses finite validated options")
}

/// A later stage's key is its parent's key bytes, once and length-prefixed so
/// the boundary is unambiguous, followed by the stage's own inputs. Serializing
/// the parent bytes as a JSON value instead wrote each byte as a decimal number,
/// which grew a page with large manual zones about thirtyfold by Content.
fn nested(parent: &StageCacheKey, own: &impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(size_of::<u64>() + parent.options.len() + 256);
    bytes.extend_from_slice(&(parent.options.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&parent.options);
    serde_json::to_writer(&mut bytes, own)
        .expect("cache key serialization uses finite validated options");
    bytes
}

impl StageCacheKey {
    fn resident_bytes(&self) -> usize {
        let path_bytes = match &self.source.identity {
            #[cfg(test)]
            SourceIdentity::File { path, .. } => path.as_os_str().len(),
            SourceIdentity::InMemory => 0,
            #[cfg(any(test, feature = "wasm-exports"))]
            SourceIdentity::ContentDigest { .. } => 0,
        };
        size_of::<Self>()
            .saturating_add(path_bytes)
            .saturating_add(self.options.len())
    }

    /// Decode is independent of cleanup behavior. Guardrails remain in the key
    /// because a raster accepted under one request must not bypass stricter
    /// max-pixel or max-dimension limits in another request.
    pub(crate) fn decoded(
        source: &SourceFingerprint,
        color: bool,
        options: &CleanupOptions,
    ) -> Self {
        Self {
            source: source.clone(),
            stage: if color {
                CacheStage::DecodedColor
            } else {
                CacheStage::DecodedGray
            },
            options: serialized(&(options.max_pixels, options.max_dimension)),
        }
    }

    /// Analysis-level construction and layout normalization consume source DPI,
    /// orthogonal rotation, illumination normalization, and calibration policy.
    /// Manual content, picture, and fill regions veto automatic blank-page
    /// cleanup, so they are included for every output mode. The quality raster,
    /// layout analysis, recommendation, mixed-layer, and text-axis flags decide
    /// which artifact fields are computed at all, so all belong in the key.
    /// Margins, placement, binarization, thickness, and despeckling are
    /// later-stage concerns and intentionally do not invalidate this artifact.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analysis(
        source: &SourceFingerprint,
        options: &CleanupOptions,
        prepare_quality_raster: bool,
        recommend_output_mode: bool,
        analyze_layout: bool,
        create_mixed_layers: bool,
        needs_text_axis: bool,
        calibration: CalibrationConfig,
    ) -> Self {
        Self {
            source: source.clone(),
            stage: CacheStage::Analysis,
            options: serialized(&(
                (
                    options.dpi.to_bits(),
                    options.source_dpi().to_bits(),
                    options.source_background_dpi.map(f64::to_bits),
                    options.trusted_mrc_source_available,
                ),
                options.rotation,
                options.normalize_illumination,
                options.output_mode,
                &options.manual_content_boxes,
                &options.automatic_content_boxes,
                options.crop_content,
                options.prefer_soft_alpha_foreground,
                &options.manual_zones.picture,
                &options.manual_zones.fill,
                prepare_quality_raster,
                recommend_output_mode,
                analyze_layout,
                create_mixed_layers,
                needs_text_axis,
                calibration_key(calibration),
            )),
        }
    }

    /// Split detection consumes the analysis artifact plus layout policy, OCR
    /// single-page routing, manual cutter, the optional document prior, and
    /// the page plan's sealed source geometry, which replays the certified
    /// leaf boundaries and owned acquisition marks the artifact is read from.
    /// It does not consume margins, placement, crop, thickness, or despeckling.
    pub(crate) fn split(
        options: &CleanupOptions,
        analysis_key: &Self,
        document_prior: Option<crate::split::DocumentPrior>,
    ) -> Self {
        Self {
            source: analysis_key.source.clone(),
            stage: CacheStage::Split,
            options: nested(
                analysis_key,
                &(
                    options.ocr_mode,
                    options.layout,
                    options.facing_pair_geometry,
                    options.manual_split_x,
                    options.automatic_split,
                    document_prior,
                    &options.source_cleanup_geometry,
                ),
            ),
        }
    }

    /// Per-region deskew consumes the normalized analysis raster, calibration,
    /// and split-derived region geometry. Output margins, placement, thickness,
    /// binarization, and despeckling cannot affect it.
    pub(crate) fn deskew(
        options: &CleanupOptions,
        split_key: &Self,
        region: scan_primitives::Rect,
    ) -> Self {
        Self {
            source: split_key.source.clone(),
            stage: CacheStage::Deskew,
            options: nested(
                split_key,
                &(
                    rect_key(region),
                    options.dpi.to_bits(),
                    options.ocr_polarity_only,
                    options.manual_skew_degrees.map(f64::to_bits),
                    &options.automatic_skew_degrees,
                ),
            ),
        }
    }

    /// Content detection consumes the deskewed/dewarped analysis raster and
    /// manual content geometry. Dewarp policy is included because it changes
    /// the coordinate space being inspected. Margins, crop enablement,
    /// placement, match-page-size, binarization, thickness, and despeckling are
    /// deliberately excluded: they are applied after content is detected.
    pub(crate) fn content(
        options: &CleanupOptions,
        deskew_key: &Self,
        half: crate::engine::render::PageHalf,
    ) -> Self {
        Self {
            source: deskew_key.source.clone(),
            stage: CacheStage::Content,
            options: nested(
                deskew_key,
                &(
                    half,
                    &options.manual_content_boxes,
                    &options.automatic_content_boxes,
                    &options.dewarp,
                    options.experimental.auto_dewarp,
                    options.experimental.auto_dewarp_depth.map(f64::to_bits),
                ),
            ),
        }
    }
}

fn rect_key(rect: scan_primitives::Rect) -> [u64; 4] {
    [
        rect.x.to_bits(),
        rect.y.to_bits(),
        rect.width.to_bits(),
        rect.height.to_bits(),
    ]
}

fn calibration_key(config: CalibrationConfig) -> [bool; 9] {
    [
        config.content_neighborhood,
        config.content_dilation,
        config.content_block_gaps,
        config.content_min_block_area,
        config.content_dirt_radius,
        config.despeckle_substantial_area,
        config.despeckle_analysis_scale,
        config.local_threshold_radius,
        config.multiscale_local_threshold,
    ]
}

struct CacheEntry {
    value: Arc<dyn Any + Send + Sync>,
    bytes: usize,
    last_used: u64,
}

pub(crate) struct ByteLru {
    budget_bytes: usize,
    resident_bytes: usize,
    clock: u64,
    // Both indexes hold an Arc to the same key allocation. Keeping a deep
    // clone in the ordering index would make the byte charge understated.
    entries: HashMap<Arc<StageCacheKey>, CacheEntry>,
    lru_order: BTreeMap<u64, Arc<StageCacheKey>>,
}

impl ByteLru {
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            resident_bytes: 0,
            clock: 0,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
        }
    }

    pub(crate) fn get<T: Any + Send + Sync>(&mut self, key: &StageCacheKey) -> Option<Arc<T>> {
        let (previous_clock, stored_key) = {
            let (stored_key, entry) = self.entries.get_key_value(key)?;
            (entry.last_used, Arc::clone(stored_key))
        };
        let clock = self.next_clock();
        self.lru_order.remove(&previous_clock);
        self.lru_order.insert(clock, stored_key);
        let entry = self
            .entries
            .get_mut(key)
            .expect("cache entry remains present while it is being touched");
        entry.last_used = clock;
        Arc::clone(&entry.value).downcast::<T>().ok()
    }

    pub(crate) fn insert<T: Any + Send + Sync>(
        &mut self,
        key: StageCacheKey,
        value: Arc<T>,
        bytes: usize,
    ) {
        let key = Arc::new(key);
        self.remove_key(key.as_ref());
        let resident_bytes = bytes.saturating_add(key.resident_bytes());
        if resident_bytes > self.budget_bytes {
            return;
        }
        let clock = self.next_clock();
        self.resident_bytes = self.resident_bytes.saturating_add(resident_bytes);
        self.lru_order.insert(clock, Arc::clone(&key));
        self.entries.insert(
            key,
            CacheEntry {
                value,
                bytes: resident_bytes,
                last_used: clock,
            },
        );
        while self.resident_bytes > self.budget_bytes {
            let Some((oldest_clock, oldest)) = self
                .lru_order
                .first_key_value()
                .map(|(clock, key)| (*clock, Arc::clone(key)))
            else {
                break;
            };
            self.lru_order.remove(&oldest_clock);
            if let Some(evicted) = self.entries.remove(oldest.as_ref()) {
                self.resident_bytes = self.resident_bytes.saturating_sub(evicted.bytes);
            }
        }
    }

    fn remove_key(&mut self, key: &StageCacheKey) {
        if let Some(replaced) = self.entries.remove(key) {
            self.lru_order.remove(&replaced.last_used);
            self.resident_bytes = self.resident_bytes.saturating_sub(replaced.bytes);
        }
    }

    fn next_clock(&mut self) -> u64 {
        if self.clock == u64::MAX {
            let mut ordered = self
                .entries
                .iter()
                .map(|(key, entry)| (entry.last_used, key.clone()))
                .collect::<Vec<_>>();
            ordered.sort_unstable_by_key(|(clock, _)| *clock);
            self.lru_order.clear();
            self.clock = 0;
            for (_, key) in ordered {
                self.clock += 1;
                if let Some(entry) = self.entries.get_mut(key.as_ref()) {
                    entry.last_used = self.clock;
                    self.lru_order.insert(self.clock, key);
                }
            }
        }
        self.clock += 1;
        self.clock
    }

    #[cfg(any(test, feature = "wasm-exports"))]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.resident_bytes = 0;
        self.clock = 0;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    #[cfg(test)]
    fn contains(&self, key: &StageCacheKey) -> bool {
        self.entries.contains_key(key)
    }
}

#[derive(Clone)]
pub(crate) struct PageCache {
    pub(crate) shared: Arc<Mutex<ByteLru>>,
    pub(crate) source: SourceFingerprint,
}

impl PageCache {
    pub(crate) fn new(shared: Arc<Mutex<ByteLru>>, source: SourceFingerprint) -> Self {
        Self { shared, source }
    }

    #[cfg(any(test, feature = "wasm-exports"))]
    pub(crate) fn clear(&self) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::render::{analyze_page_with_color_and_document_prior_cached, PageAnalysisResult},
        protocol::progress::PageStageTimings,
        split::DocumentPrior,
        MarginsMm, OrthogonalRotation,
    };
    use scan_primitives::GrayImage;

    fn source(page_index: usize) -> SourceFingerprint {
        SourceFingerprint {
            identity: SourceIdentity::File {
                path: PathBuf::from("/tmp/source.png"),
                file_size: 123,
                modified_nanos: 456,
            },
            page_index,
        }
    }

    fn analyze_page_with_document_prior_cached(
        source: &GrayImage,
        options: &CleanupOptions,
        document_prior: Option<DocumentPrior>,
        cache: &PageCache,
        timings: &mut PageStageTimings,
    ) -> Result<PageAnalysisResult, String> {
        analyze_page_with_color_and_document_prior_cached(
            source,
            None,
            options,
            document_prior,
            true,
            true,
            cache,
            timings,
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn evicts_least_recently_used_entries_by_bytes() {
        let options = CleanupOptions::default();
        let key_a = StageCacheKey::decoded(&source(0), false, &options);
        let key_b = StageCacheKey::decoded(&source(1), false, &options);
        let key_c = StageCacheKey::decoded(&source(2), false, &options);
        let entry_bytes = key_a.resident_bytes() + 4;
        let mut cache = ByteLru::new(entry_bytes * 2);
        cache.insert(key_a.clone(), Arc::new(1_u32), 4);
        cache.insert(key_b.clone(), Arc::new(2_u32), 4);
        let stored_key = cache
            .entries
            .keys()
            .find(|candidate| candidate.as_ref() == &key_a)
            .unwrap();
        let ordered_key = cache
            .lru_order
            .values()
            .find(|candidate| candidate.as_ref() == &key_a)
            .unwrap();
        assert!(Arc::ptr_eq(stored_key, ordered_key));
        assert_eq!(*cache.get::<u32>(&key_a).unwrap(), 1);
        cache.insert(key_c.clone(), Arc::new(3_u32), 4);
        assert!(cache.contains(&key_a));
        assert!(!cache.contains(&key_b));
        assert!(cache.contains(&key_c));
        assert_eq!(cache.resident_bytes, entry_bytes * 2);
    }

    #[test]
    fn key_mismatch_and_type_mismatch_are_isolated() {
        let options = CleanupOptions::default();
        let key_a = StageCacheKey::decoded(&source(0), false, &options);
        let key_b = StageCacheKey::decoded(&source(1), false, &options);
        let mut cache = ByteLru::new(key_a.resident_bytes() + 4);
        cache.insert(key_a.clone(), Arc::new(7_u32), 4);
        assert!(cache.get::<u32>(&key_b).is_none());
        assert!(cache.get::<String>(&key_a).is_none());
        assert_eq!(*cache.get::<u32>(&key_a).unwrap(), 7);
    }

    #[test]
    fn later_stage_keys_carry_their_parent_key_once() {
        // The per-page manual-zone cap allows 128 fill polygons of 64 points.
        let mut options = CleanupOptions::default();
        options.manual_zones.fill = (0..128)
            .map(|zone| crate::domain::options::NormalizedZonePolygon {
                points: (0..64)
                    .map(|point| crate::domain::options::NormalizedZonePoint {
                        x: 0.123_456_789 + f64::from(zone) / 1_000.0,
                        y: 0.987_654_321 - f64::from(point) / 1_000.0,
                    })
                    .collect(),
                rotation: OrthogonalRotation::None,
            })
            .collect();
        let region = scan_primitives::Rect {
            x: 0.0,
            y: 0.0,
            width: 1_000.0,
            height: 1_500.0,
        };
        let content_key = |options: &CleanupOptions| {
            let analysis = StageCacheKey::analysis(
                &source(0),
                options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            );
            let split = StageCacheKey::split(options, &analysis, None);
            let deskew = StageCacheKey::deskew(options, &split, region);
            let content =
                StageCacheKey::content(options, &deskew, crate::engine::render::PageHalf::Full);
            (analysis, content)
        };

        let (analysis, content) = content_key(&options);
        assert!(
            content.options.len() < analysis.options.len() + 4_096,
            "content key {} bytes over an analysis key of {} bytes",
            content.options.len(),
            analysis.options.len(),
        );
        let mut moved = options.clone();
        moved.manual_zones.fill[127].points[63].x += 0.001;
        assert_ne!(content, content_key(&moved).1);
    }

    #[test]
    fn split_key_tracks_the_sealed_source_geometry() {
        use crate::domain::source_geometry::{
            SourceCleanupGeometry, SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
        };
        let source = source(0);
        let mut options = CleanupOptions::default();
        let analysis = StageCacheKey::analysis(
            &source,
            &options,
            true,
            true,
            true,
            true,
            true,
            CalibrationConfig::default(),
        );
        let unsealed = StageCacheKey::split(&options, &analysis, None);
        options.source_cleanup_geometry = Some(SourceCleanupGeometry {
            schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
            rotation_degrees: crate::OrthogonalRotation::None,
            grid_width_px: 100,
            grid_height_px: 80,
            leaf_boundaries: None,
            vertical_ownership: Vec::new(),
        });
        assert_ne!(unsealed, StageCacheKey::split(&options, &analysis, None));
    }

    #[test]
    fn analysis_key_ignores_margins_but_not_rotation() {
        let source = source(0);
        let mut options = CleanupOptions::default();
        let baseline = StageCacheKey::analysis(
            &source,
            &options,
            true,
            true,
            true,
            true,
            true,
            CalibrationConfig::default(),
        );
        options.margins_mm = Some(MarginsMm {
            left_mm: 25.0,
            ..MarginsMm::default()
        });
        assert_eq!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default()
            )
        );
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &options,
                true,
                false,
                true,
                true,
                true,
                CalibrationConfig::default()
            )
        );
        // A layout-free artifact carries no picture mask, text axis or split,
        // so it must never be served to a caller that asked for them.
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &options,
                true,
                true,
                false,
                true,
                true,
                CalibrationConfig::default()
            )
        );
        // An artifact built without text-axis detection must not be served to a
        // caller that requires text_axis.
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &options,
                true,
                true,
                true,
                true,
                false,
                CalibrationConfig::default()
            )
        );
        options.rotation = OrthogonalRotation::Clockwise90;
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default()
            )
        );
    }

    #[test]
    fn analysis_key_tracks_manual_blank_page_vetoes() {
        let source = source(0);
        let baseline_options = CleanupOptions::default();
        let baseline = StageCacheKey::analysis(
            &source,
            &baseline_options,
            true,
            true,
            true,
            true,
            true,
            CalibrationConfig::default(),
        );

        let mut content_options = baseline_options.clone();
        content_options.manual_content_boxes.full = Some(crate::NormalizedRect {
            x: 0.2,
            y: 0.2,
            width: 0.6,
            height: 0.6,
            rotation: crate::OrthogonalRotation::None,
        });
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &content_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut source_dpi_options = baseline_options.clone();
        source_dpi_options.source_dpi = Some(150.0);
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &source_dpi_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut source_background_dpi_options = baseline_options.clone();
        source_background_dpi_options.source_background_dpi = Some(120.0);
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &source_background_dpi_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut trusted_mrc_options = baseline_options.clone();
        trusted_mrc_options.trusted_mrc_source_available = true;
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &trusted_mrc_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut crop_options = baseline_options.clone();
        crop_options.crop_content = false;
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &crop_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut automatic_content_options = baseline_options.clone();
        automatic_content_options.automatic_content_boxes.full = Some(crate::NormalizedRect {
            x: 0.2,
            y: 0.2,
            width: 0.6,
            height: 0.6,
            rotation: crate::OrthogonalRotation::None,
        });
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &automatic_content_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut alpha_options = baseline_options.clone();
        alpha_options.prefer_soft_alpha_foreground = Some(true);
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &alpha_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &baseline_options,
                true,
                true,
                true,
                false,
                true,
                CalibrationConfig::default(),
            ),
        );

        let mut picture_options = baseline_options;
        picture_options
            .manual_zones
            .picture
            .push(crate::PictureZone {
                polygon: crate::NormalizedZonePolygon {
                    points: vec![
                        crate::NormalizedZonePoint { x: 0.2, y: 0.2 },
                        crate::NormalizedZonePoint { x: 0.8, y: 0.2 },
                        crate::NormalizedZonePoint { x: 0.8, y: 0.8 },
                    ],
                    rotation: crate::OrthogonalRotation::None,
                },
                layer: crate::PictureZoneLayer::Painter2,
            });
        assert_ne!(
            baseline,
            StageCacheKey::analysis(
                &source,
                &picture_options,
                true,
                true,
                true,
                true,
                true,
                CalibrationConfig::default(),
            ),
        );
    }

    #[test]
    fn cached_analysis_is_transparent_and_margin_changes_reuse_early_stages() {
        let mut image = GrayImage::new(160, 100, 245);
        for y in 20..80 {
            for x in 30..130 {
                if x % 13 < 3 || y % 17 < 2 {
                    image.set(x, y, 30);
                }
            }
        }
        let shared = Arc::new(Mutex::new(ByteLru::new(8 * 1024 * 1024)));
        let cache = PageCache::new(shared, source(0));
        let options = CleanupOptions::default();
        let mut cold_timings = PageStageTimings::default();
        let cold = analyze_page_with_document_prior_cached(
            &image,
            &options,
            None,
            &cache,
            &mut cold_timings,
        )
        .unwrap();

        let mut margin_options = options.clone();
        margin_options.margins_mm = Some(MarginsMm {
            left_mm: 12.0,
            top_mm: 9.0,
            right_mm: 7.0,
            bottom_mm: 5.0,
        });
        let mut cached_timings = PageStageTimings::default();
        let cached = analyze_page_with_document_prior_cached(
            &image,
            &margin_options,
            None,
            &cache,
            &mut cached_timings,
        )
        .unwrap();

        assert!(cold_timings.analysis_level_ms > 0.0);
        assert!(cold_timings.normalization_ms > 0.0);
        assert_eq!(cached_timings.analysis_level_ms, 0.0);
        assert_eq!(cached_timings.normalization_ms, 0.0);
        assert_eq!(cold.classification, cached.classification);
        assert_eq!(cold.confidence, cached.confidence);
        assert_eq!(cold.cutter_x, cached.cutter_x);
        assert_eq!(cold.split_seam, cached.split_seam);

        let mut repeat_timings = PageStageTimings::default();
        let repeat = analyze_page_with_document_prior_cached(
            &image,
            &options,
            None,
            &cache,
            &mut repeat_timings,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&cold.outputs).unwrap(),
            serde_json::to_value(&repeat.outputs).unwrap()
        );
        assert_eq!(cold.classification, repeat.classification);
        assert_eq!(cold.confidence, repeat.confidence);
        assert_eq!(cold.cutter_x, repeat.cutter_x);
        assert_eq!(cold.split_seam, repeat.split_seam);
    }

    fn hex_digest(bytes: [u8; 32]) -> String {
        let mut out = String::with_capacity(64);
        for byte in bytes {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        let mut empty = Sha256::new();
        empty.update(b"");
        assert_eq!(
            hex_digest(empty.finalize()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut abc = Sha256::new();
        abc.update(b"abc");
        assert_eq!(
            hex_digest(abc.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // 56 bytes exercises the two-block padding boundary.
        let msg = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let mut single = Sha256::new();
        single.update(msg);
        let single_digest = single.finalize();
        assert_eq!(
            hex_digest(single_digest),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // Chunked updates must match single-shot hashing byte for byte.
        let mut chunked = Sha256::new();
        for chunk in msg.chunks(7) {
            chunked.update(chunk);
        }
        assert_eq!(chunked.finalize(), single_digest);
    }

    #[test]
    fn content_digest_fingerprints_isolate_different_rasters_at_same_page_index() {
        let mut image_a = GrayImage::new(160, 100, 245);
        for y in 20..80 {
            for x in 20..70 {
                if x % 11 < 3 || y % 13 < 2 {
                    image_a.set(x, y, 25);
                }
            }
        }
        let mut image_b = GrayImage::new(160, 100, 245);
        for y in 20..80 {
            for x in 90..145 {
                if x % 9 < 3 || y % 15 < 2 {
                    image_b.set(x, y, 25);
                }
            }
        }

        let mut hash_a = Sha256::new();
        hash_a.update(image_a.data());
        let fp_a = SourceFingerprint::from_content_digest(
            0,
            hash_a.finalize(),
            image_a.data().len() as u64,
        );

        let mut hash_b = Sha256::new();
        hash_b.update(image_b.data());
        let fp_b = SourceFingerprint::from_content_digest(
            0,
            hash_b.finalize(),
            image_b.data().len() as u64,
        );

        assert_ne!(fp_a, fp_b);
        assert_ne!(fp_a, SourceFingerprint::in_memory(0));
        assert_ne!(fp_a, source(0));

        let shared = Arc::new(Mutex::new(ByteLru::new(8 * 1024 * 1024)));
        let cache_a = PageCache::new(Arc::clone(&shared), fp_a);
        let cache_b = PageCache::new(Arc::clone(&shared), fp_b);
        let options = CleanupOptions::default();

        let mut timings_a = PageStageTimings::default();
        let result_a = analyze_page_with_document_prior_cached(
            &image_a,
            &options,
            None,
            &cache_a,
            &mut timings_a,
        )
        .unwrap();

        let mut timings_b = PageStageTimings::default();
        let result_b = analyze_page_with_document_prior_cached(
            &image_b,
            &options,
            None,
            &cache_b,
            &mut timings_b,
        )
        .unwrap();

        assert!(timings_b.analysis_level_ms > 0.0);
        assert!(timings_b.normalization_ms > 0.0);
        assert_ne!(
            serde_json::to_value(&result_a.outputs).unwrap(),
            serde_json::to_value(&result_b.outputs).unwrap()
        );
    }

    #[test]
    fn page_cache_clear_drops_entries_and_resets_resident_bytes() {
        let options = CleanupOptions::default();
        let key_a = StageCacheKey::decoded(&source(0), false, &options);
        let key_b = StageCacheKey::decoded(&source(1), false, &options);
        let shared = Arc::new(Mutex::new(ByteLru::new(1024 * 1024)));
        let cache = PageCache::new(Arc::clone(&shared), source(0));
        {
            let mut lru = shared.lock().unwrap();
            lru.insert(key_a.clone(), Arc::new(1_u32), 4);
            lru.insert(key_b.clone(), Arc::new(2_u32), 4);
            assert_eq!(lru.len(), 2);
            assert!(lru.resident_bytes() > 0);
        }
        cache.clear();
        let mut lru = shared.lock().unwrap();
        assert_eq!(lru.len(), 0);
        assert_eq!(lru.resident_bytes(), 0);
        assert!(lru.get::<u32>(&key_a).is_none());
        assert!(lru.get::<u32>(&key_b).is_none());
    }
}
