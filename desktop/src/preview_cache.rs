//! Bounded per-profile background preview cache for huge documents (D44).
//!
//! Stores tiny (~3–5 KB) JPEG previews keyed by the file's SHA-256 content hash
//! strictly under Next's own profile root (`<profile_root>/preview-cache/`, D29), or in
//! the private folder of a diagnostic session (`application::state_root`): never beside
//! the document, never inside Electron's profile, and never uploaded.
//! Populated only while idle on non-Low hosts so fast scrollbar scrubbing across
//! 2,000+ page documents can display an instant stand-in without waking the engine.
//! The previews of a protected PDF stay in memory.

use crate::store::fsio;
use image::codecs::jpeg::JpegEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Only huge documents warm a background full-document preview cache.
pub(crate) const MIN_PAGES_FOR_WARM: usize = 100;
/// Target preview raster width (~3–5 KB JPEG per page, ~10–11 MB for 2,280 pages).
pub(crate) const PREVIEW_WIDTH_PX: u32 = 128;
/// Bounded in-memory cap for preloaded compressed preview JPEGs per open document.
pub(crate) const MAX_IN_MEMORY_BYTES: usize = 16 << 20;
/// Idle wait after the last user input before background full-book warming begins.
pub(crate) const IDLE_DELAY: Duration = Duration::from_secs(2);
/// Shorter idle wait after the visible page settles before pre-warming the first
/// screen of Pages-sidebar thumbnails around the current page at low priority. The
/// engine cannot interrupt a scan's decode, so a series of zooms or page turns
/// must not find one running.
pub(crate) const SIDEBAR_PREWARM_DELAY: Duration = Duration::from_secs(1);
/// Number of thumbnails around the current page warmed in advance so opening the
/// Pages sidebar at rest paints the first screen complete in one step.
pub(crate) const SIDEBAR_PREWARM_PAGES: usize = 12;
/// Gentle pacing between consecutive idle preview renders.
pub(crate) const PAGE_PACE_DELAY: Duration = Duration::from_millis(12);

const JPEG_QUALITY: u8 = 58;
/// Version 2 also stored the previews of protected PDFs, which its folders do not tell apart.
const SCHEMA_VERSION: u32 = 3;
const META_NAME: &str = "meta.json";
const MAX_TOTAL_BYTES: u64 = 128 << 20;
const MAX_DOCUMENTS: usize = 32;
const MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    schema_version: u32,
    touched_ms: u64,
    page_count: usize,
    width: u32,
}

/// Held while the root is cleaned or a document's folder is made in it.
static ROOT: Mutex<()> = Mutex::new(());

/// One document's previews, in `<profile_root>/preview-cache/<sha256>/` or only in memory.
#[derive(Debug, Clone)]
pub(crate) struct DocCache {
    /// None keeps the previews in memory, with the viewer that made them.
    dir: Option<PathBuf>,
    max_bytes: u64,
    stored_bytes: Arc<AtomicU64>,
    #[cfg(test)]
    disk_decodes: Arc<AtomicU64>,
}

impl DocCache {
    /// For a document whose pages must not reach the disk.
    pub(crate) fn in_memory() -> Self {
        Self {
            dir: None,
            max_bytes: MAX_IN_MEMORY_BYTES as u64,
            stored_bytes: Arc::default(),
            #[cfg(test)]
            disk_decodes: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn disk_decode_count(&self) -> u64 {
        self.disk_decodes.load(Ordering::Relaxed)
    }

    pub(crate) fn is_in_memory(&self) -> bool {
        self.dir.is_none()
    }

    /// Whether this document's previews have already reached their byte cap.
    pub(crate) fn budget_reached(&self) -> bool {
        self.stored_bytes.load(Ordering::Relaxed) >= self.max_bytes
    }

    pub(crate) fn disk_bytes(&self) -> u64 {
        if self.is_in_memory() {
            return 0;
        }
        self.stored_bytes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Writes one GPUI BGRA8 preview tile as a compact JPEG atomically into the
    /// cache, unless it is in memory, and returns the encoded JPEG bytes for
    /// bounded in-memory lookup.
    /// Refuses the write once this document would exceed `max_bytes` (R04.4).
    pub(crate) fn write_page_bgra(
        &self,
        page: u32,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> io::Result<Arc<[u8]>> {
        let jpeg = encode_bgra_to_jpeg(bgra, width, height)
            .ok_or_else(|| io::Error::other("failed to encode preview JPEG"))?;
        let path = self.dir.as_ref().map(|dir| page_path(dir, page));
        let prev_len = path
            .as_ref()
            .and_then(|path| fs::metadata(path).ok())
            .map_or(0, |m| m.len());
        let new_len = jpeg.len() as u64;
        let current = self.stored_bytes.load(Ordering::Relaxed);
        let projected = current.saturating_sub(prev_len).saturating_add(new_len);
        if projected > self.max_bytes {
            return Err(io::Error::other("preview cache byte budget reached"));
        }
        if let Some(path) = path {
            fsio::write_private(&path, &jpeg)?;
        }
        self.stored_bytes.store(projected, Ordering::Relaxed);
        Ok(Arc::from(jpeg))
    }

    /// Reads and decodes one cached page JPEG into GPUI BGRA8 pixel bytes.
    pub(crate) fn read_page_bgra(&self, page: u32) -> io::Result<(u32, u32, Vec<u8>)> {
        let dir = self.dir.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let bytes = fs::read(page_path(dir, page))?;
        #[cfg(test)]
        self.disk_decodes.fetch_add(1, Ordering::Relaxed);
        decode_jpeg_to_bgra(&bytes).ok_or_else(|| io::Error::other("corrupt preview JPEG"))
    }
}

fn page_path(dir: &Path, page: u32) -> PathBuf {
    dir.join(format!("p{page:06}.jpg"))
}

/// Returns Next's isolated preview-cache root (D29) for a session with `profile`, or for a
/// diagnostic one without. Never writes beside the document.
pub(crate) fn cache_root(profile: Option<&Path>) -> io::Result<PathBuf> {
    if !crate::version::is_packaged()
        && let Some(dir) = std::env::var_os("EVB_NEXT_PREVIEW_CACHE_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    {
        return Ok(dir);
    }
    Ok(crate::application::state_root(profile)?.join("preview-cache"))
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Hash the whole document through one handle, including any tail.
pub(crate) fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(crate::store::witness::hex(&hash.finalize()));
        }
        hash.update(&buf[..n]);
    }
}

/// Result of opening a document's content-hashed preview cache on a background thread.
pub(crate) struct OpenedCache {
    pub(crate) cache: DocCache,
    pub(crate) pages: HashSet<u32>,
    pub(crate) jpegs: HashMap<u32, Arc<[u8]>>,
    pub(crate) jpeg_bytes: usize,
}

/// Opens (or initializes) a document's content-hashed preview cache directory,
/// prunes stale/oversized sibling caches, and preloads up to `MAX_IN_MEMORY_BYTES`
/// of compressed JPEG previews so fast scrubbing decodes on Frame 1 without disk I/O.
pub(crate) fn open_document(
    root: &Path,
    grant: &crate::application::grant::Grant,
    page_count: usize,
    now: u64,
) -> io::Result<OpenedCache> {
    let mut hash = Sha256::new();
    grant.read_verified(|bytes| hash.update(bytes))?;
    open_document_with_hash(
        root,
        &crate::store::witness::hex(&hash.finalize()),
        page_count,
        now,
    )
}

pub(crate) fn open_document_with_hash(
    root: &Path,
    hash: &str,
    page_count: usize,
    now: u64,
) -> io::Result<OpenedCache> {
    if !is_valid_hash(hash) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid preview cache content hash",
        ));
    }
    let _root = ROOT.lock().unwrap_or_else(|e| e.into_inner());
    fsio::private_dir(root)?;
    let dir = root.join(hash);
    fsio::private_dir(&dir)?;
    if !is_current(&dir)
        && let Ok(entries) = fs::read_dir(&dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.starts_with('p') && s.ends_with(".jpg"))
            {
                let _ = fsio::remove(&entry.path());
            }
        }
    }
    let meta = Meta {
        schema_version: SCHEMA_VERSION,
        touched_ms: now,
        page_count,
        width: PREVIEW_WIDTH_PX,
    };
    let meta_bytes = serde_json::to_vec(&meta).map_err(io::Error::other)?;
    fsio::write_private(&dir.join(META_NAME), &meta_bytes)?;
    prune(
        root,
        now,
        MAX_AGE_MS,
        MAX_DOCUMENTS,
        MAX_TOTAL_BYTES,
        Some(hash),
    );
    let (pages, jpegs, jpeg_bytes) = scan_and_preload_pages(&dir, page_count, MAX_IN_MEMORY_BYTES);
    let initial_bytes = dir_size(&dir);
    Ok(OpenedCache {
        cache: DocCache {
            dir: Some(dir),
            max_bytes: MAX_TOTAL_BYTES,
            stored_bytes: Arc::new(AtomicU64::new(initial_bytes)),
            #[cfg(test)]
            disk_decodes: Arc::default(),
        },
        pages,
        jpegs,
        jpeg_bytes,
    })
}

/// Whether this version made the document folder `dir`.
fn is_current(dir: &Path) -> bool {
    read_meta(dir)
        .is_some_and(|meta| meta.schema_version == SCHEMA_VERSION && meta.width == PREVIEW_WIDTH_PX)
}

/// At the start: removes what other versions stored, since it can be of protected PDFs. The
/// previews of the others come back while the app is idle.
pub(crate) fn remove_other_versions(root: &Path) {
    let _root = ROOT.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    fsio::keep_private(root);
    for entry in entries.flatten() {
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir
            && entry.file_name().to_str().is_some_and(is_valid_hash)
            && !is_current(&entry.path())
        {
            let _ = fsio::remove(&entry.path());
        }
    }
}

/// Removes the previews under `root`, which no viewer uses, and nothing else that is there: the
/// user can have put a file beside them.
pub(crate) fn remove_all(root: &Path) -> io::Result<()> {
    // One that another program holds does not keep the others.
    let mut removed = Ok(());
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.file_name().to_str().is_some_and(is_valid_hash) {
            removed = removed.and(remove_files(&entry.path()));
        }
    }
    let _ = fs::remove_dir(root);
    removed
}

fn remove_files(dir: &Path) -> io::Result<()> {
    let mut removed = Ok(());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name().to_str().is_some_and(is_cache_file) {
            removed = removed.and(fsio::remove(&entry.path()));
        }
    }
    // Anything else in it keeps the folder.
    let _ = fs::remove_dir(dir);
    removed
}

/// Whether this cache writes a file of this name: the metadata, a page, or either of them on its
/// way (`fsio::write_atomic`).
fn is_cache_file(name: &str) -> bool {
    let is_id = |id: &str| {
        id.len() == 36
            && id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    };
    let name = name
        .strip_suffix(".tmp")
        .and_then(|rest| rest.rsplit_once('.'))
        .filter(|(_, id)| is_id(id))
        .map_or(name, |(target, _)| target);
    let page = name
        .strip_prefix('p')
        .and_then(|rest| rest.strip_suffix(".jpg"))
        .and_then(|page| page.parse().ok());
    name == META_NAME || page.is_some_and(|page| page_path(Path::new(""), page) == Path::new(name))
}

fn is_valid_hash(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn scan_and_preload_pages(
    dir: &Path,
    page_count: usize,
    max_preload_bytes: usize,
) -> (HashSet<u32>, HashMap<u32, Arc<[u8]>>, usize) {
    let mut pages = HashSet::new();
    let mut jpegs = HashMap::new();
    let mut jpeg_bytes = 0usize;
    let Ok(entries) = fs::read_dir(dir) else {
        return (pages, jpegs, jpeg_bytes);
    };
    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(rest) = name.strip_prefix('p').and_then(|s| s.strip_suffix(".jpg"))
            && let Ok(page) = rest.parse::<u32>()
            && page >= 1
            && (page as usize) <= page_count
        {
            pages.insert(page);
            found.push((page, entry.path()));
        }
    }
    found.sort_by_key(|(page, _)| *page);
    for (page, path) in found {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if jpeg_bytes.saturating_add(bytes.len()) > max_preload_bytes {
            break;
        }
        jpeg_bytes += bytes.len();
        jpegs.insert(page, Arc::from(bytes));
    }
    (pages, jpegs, jpeg_bytes)
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn read_meta(dir: &Path) -> Option<Meta> {
    serde_json::from_slice(&fs::read(dir.join(META_NAME)).ok()?).ok()
}

/// When `dir` was last used. A time after `now` comes from a clock that was ahead: it counts as
/// `now`, and is stored so, or the entry would stay the newest until the clock catches up.
fn touched_by(dir: &Path, now: u64) -> u64 {
    // Without a readable record the folder's own time counts. Version 0 keeps
    // its pages unusable even after the clock correction.
    let mut meta = read_meta(dir).unwrap_or_else(|| Meta {
        schema_version: 0,
        touched_ms: fs::metadata(dir)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64),
        page_count: 0,
        width: 0,
    });
    if meta.touched_ms <= now {
        return meta.touched_ms;
    }
    meta.touched_ms = now;
    if let Ok(bytes) = serde_json::to_vec(&meta) {
        let _ = fsio::write_atomic(&dir.join(META_NAME), &bytes);
    }
    now
}

/// Removes expired document caches and evicts oldest entries until both
/// `max_docs` and `max_bytes` are satisfied. Never deletes `keep_hash`'s
/// directory, but trims its `p*.jpg` page files if the active book alone
/// exceeds `max_bytes` (R04.4).
pub(crate) fn prune(
    root: &Path,
    now: u64,
    max_age_ms: u64,
    max_docs: usize,
    max_bytes: u64,
    keep_hash: Option<&str>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut docs: Vec<(String, PathBuf, u64, u64)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_valid_hash(&name) {
            continue;
        }
        let touched = touched_by(&path, now);
        let bytes = dir_size(&path);
        if keep_hash != Some(name.as_str()) && now.saturating_sub(touched) > max_age_ms {
            let _ = fsio::remove(&path);
            continue;
        }
        docs.push((name, path, touched, bytes));
    }
    // Newest first so eviction pops from the tail.
    docs.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let mut total_bytes: u64 = docs.iter().map(|d| d.3).sum();
    let mut kept_count = docs.len();
    let mut kept_dir: Option<PathBuf> = None;
    for (name, path, _, bytes) in docs.into_iter().rev() {
        if keep_hash == Some(name.as_str()) {
            kept_dir = Some(path);
            continue;
        }
        if kept_count <= max_docs && total_bytes <= max_bytes {
            break;
        }
        if fsio::remove(&path).is_ok() {
            kept_count = kept_count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }
    if total_bytes > max_bytes
        && let Some(dir) = kept_dir
    {
        trim_active_dir_pages(&dir, total_bytes - max_bytes);
    }
}

fn trim_active_dir_pages(dir: &Path, mut excess: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut pages: Vec<(u32, PathBuf, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let s = name.to_str()?;
            let page = s
                .strip_prefix('p')
                .and_then(|rest| rest.strip_suffix(".jpg"))?
                .parse::<u32>()
                .ok()?;
            let len = entry.metadata().ok()?.len();
            Some((page, entry.path(), len))
        })
        .collect();
    // Evict highest page numbers first so early pages stay warm.
    pages.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path, len) in pages {
        if excess == 0 {
            break;
        }
        if fsio::remove(&path).is_ok() {
            excess = excess.saturating_sub(len);
        }
    }
}

/// Encodes GPUI BGRA8 pixels as a compact RGB JPEG (quality 65).
pub(crate) fn encode_bgra_to_jpeg(bgra: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    if width == 0 || height == 0 || bgra.len() != pixels.checked_mul(4)? {
        return None;
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for px in bgra.as_chunks::<4>().0 {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    let mut out = Vec::with_capacity(4096);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    encoder
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(out)
}

/// Reads the encoded width and height from a cached JPEG header without decoding pixels.
pub(crate) fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()
        .filter(|&(w, h)| w > 0 && h > 0)
}

/// Decodes a cached JPEG directly to GPUI BGRA8 pixel bytes.
pub(crate) fn decode_jpeg_to_bgra(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some((width, height, bgra))
}

/// Returns up to `max_pages` 1-based page numbers covering the first screen of
/// thumbnails around `anchor`, ordered current page first and then the visible
/// window in ascending reading order.
pub(crate) fn first_screen_pages(anchor: usize, page_count: usize, max_pages: usize) -> Vec<u32> {
    if page_count == 0 || max_pages == 0 {
        return Vec::new();
    }
    let count = page_count.min(max_pages);
    let center = anchor.clamp(1, page_count);
    let half_before = (count - 1) / 2;
    let start = center
        .saturating_sub(half_before)
        .max(1)
        .min(page_count.saturating_sub(count) + 1);
    let end = (start + count - 1).min(page_count);
    let mut out = Vec::with_capacity(count);
    out.push(center as u32);
    for page in start..=end {
        if page != center {
            out.push(page as u32);
        }
    }
    out
}

/// Picks the next uncached 1-based page in the first sidebar screen around
/// `anchor` (current page first, then reading order), returning `None` once
/// the first screen is already cached.
pub(crate) fn next_missing_sidebar_page(
    anchor: usize,
    page_count: usize,
    cached: &HashSet<u32>,
    skip: impl Fn(u32) -> bool,
) -> Option<u32> {
    first_screen_pages(anchor, page_count, SIDEBAR_PREWARM_PAGES)
        .into_iter()
        .find(|&page| !cached.contains(&page) && !skip(page))
}

/// Picks the next uncached 1-based page outward from `anchor`, returning `None`
/// once every page in `1..=page_count` is cached or skipped by the caller.
pub(crate) fn next_missing_page(
    anchor: usize,
    page_count: usize,
    cached: &HashSet<u32>,
    skip: impl Fn(u32) -> bool,
) -> Option<u32> {
    if page_count == 0 || cached.len() >= page_count {
        return None;
    }
    let center = anchor.clamp(1, page_count);
    for dist in 0..page_count {
        if let Some(forward) = center.checked_add(dist)
            && forward <= page_count
            && !cached.contains(&(forward as u32))
            && !skip(forward as u32)
        {
            return Some(forward as u32);
        }
        if dist > 0
            && let Some(backward) = center.checked_sub(dist)
            && backward >= 1
            && !cached.contains(&(backward as u32))
            && !skip(backward as u32)
        {
            return Some(backward as u32);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_session_with_a_profile_keeps_previews_there() {
        let profile = Path::new("/profile");
        assert_eq!(
            cache_root(Some(profile)).unwrap(),
            profile.join("preview-cache")
        );
        let own = cache_root(None).unwrap();
        assert!(own.starts_with(crate::jobs::root()), "{}", own.display());
        assert!(!own.starts_with(crate::application::profile_root().unwrap()));
    }

    fn synthetic_page_rgba(w: u32, h: u32) -> Vec<u8> {
        let mut rgba = vec![245u8; (w * h * 4) as usize];
        for y in (12..h.saturating_sub(12)).step_by(10) {
            for x in 10..w.saturating_sub(10) {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = 35;
                rgba[idx + 1] = 40;
                rgba[idx + 2] = 45;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    #[test]
    fn jpeg_preview_round_trip_stays_compact_and_decodes_bgra() {
        let w = PREVIEW_WIDTH_PX;
        let h = 207;
        let rgba = synthetic_page_rgba(w, h);
        let jpeg = encode_bgra_to_jpeg(&rgba, w, h).expect("encode jpeg");
        assert!(
            jpeg.len() <= 12 * 1024,
            "160px preview JPEG should stay compact (~3-6 KB), got {} B",
            jpeg.len()
        );
        let (dw, dh, bgra) = decode_jpeg_to_bgra(&jpeg).expect("decode bgra");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(bgra.len(), (w * h * 4) as usize);
        // Verify BGRA -> JPEG RGB -> BGRA preserves R/B channels without swapping.
        let mut red_bgra_in = vec![0u8; 16 * 16 * 4];
        for px in red_bgra_in.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[30, 20, 220, 255]);
        }
        let red_jpg = encode_bgra_to_jpeg(&red_bgra_in, 16, 16).unwrap();
        let (_, _, red_bgra_out) = decode_jpeg_to_bgra(&red_jpg).unwrap();
        // In BGRA, B is byte 0 (~30) and R is byte 2 (~220).
        assert!(red_bgra_out[2] > 180 && red_bgra_out[0] < 70);
    }

    #[test]
    fn preview_cache_refuses_a_new_file_at_the_granted_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("preview-cache");
        let path = tmp.path().join("book.pdf");
        fs::write(&path, b"%PDF-1.4 original document A").unwrap();
        let grant = crate::application::grant::Grant::acquire(path.clone()).unwrap();
        fs::rename(&path, tmp.path().join("old.pdf")).unwrap();
        fs::write(&path, b"%PDF-1.4 replaced document B").unwrap();
        assert!(open_document(&root, &grant, 4, 1_000_000).is_err());
        assert!(!root.exists());
        let fresh = crate::application::grant::Grant::acquire(path.clone()).unwrap();
        assert!(open_document(&root, &fresh, 4, 1_000_000).is_ok());
        assert!(root.join(hash_file(&path).unwrap()).exists());
    }

    #[test]
    fn open_document_hashes_file_writes_atomic_and_prunes_by_age_count_and_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("preview-cache");
        let doc_a = tmp.path().join("book_a.pdf");
        fs::write(&doc_a, b"%PDF-1.4 synthetic book A").unwrap();

        let grant = crate::application::grant::Grant::acquire(doc_a.clone()).unwrap();
        let opened = open_document(&root, &grant, 200, 1_000_000).unwrap();
        let cache_a = opened.cache;
        assert!(opened.pages.is_empty());
        assert!(opened.jpegs.is_empty());
        // Never writes anything beside the document itself.
        assert_eq!(
            fs::read_dir(tmp.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with("book_a"))
                .count(),
            1
        );

        let rgba = synthetic_page_rgba(128, 166);
        let written = cache_a.write_page_bgra(42, 128, 166, &rgba).unwrap();
        assert!(!written.is_empty());
        let (w, h, bgra) = cache_a.read_page_bgra(42).unwrap();
        assert_eq!((w, h), (128, 166));
        assert_eq!(bgra.len(), (128 * 166 * 4) as usize);

        // Re-opening the same content discovers and preloads page 42 immediately.
        let reopened = open_document(&root, &grant, 200, 1_000_500).unwrap();
        assert!(reopened.pages.contains(&42));
        assert_eq!(
            reopened.jpegs.get(&42).map(|b| b.len()),
            Some(written.len())
        );

        // Seed an expired doc, an older doc, and a newer doc to test pruning.
        let h_old = format!("{:064x}", 1u64);
        let h_mid = format!("{:064x}", 2u64);
        let h_new = format!("{:064x}", 3u64);
        let c_old = open_document_with_hash(&root, &h_old, 10, 100)
            .unwrap()
            .cache;
        let c_mid = open_document_with_hash(&root, &h_mid, 10, 500_000)
            .unwrap()
            .cache;
        let c_new = open_document_with_hash(&root, &h_new, 10, 999_000)
            .unwrap()
            .cache;
        c_old.write_page_bgra(1, 128, 166, &rgba).unwrap();
        c_mid.write_page_bgra(1, 128, 166, &rgba).unwrap();
        c_new.write_page_bgra(1, 128, 166, &rgba).unwrap();

        // Age pruning removes h_old (touched at 100 vs now 1_000_000, max_age 100_000),
        // and count cap = 2 removes h_mid while keeping h_new and keep_hash.
        let keep_hash = hash_file(&doc_a).unwrap();
        prune(&root, 1_000_500, 600_000, 2, u64::MAX, Some(&keep_hash));
        assert!(!root.join(&h_old).exists(), "expired entry must be pruned");
        assert!(
            !root.join(&h_mid).exists(),
            "oldest over count cap must be pruned"
        );
        assert!(root.join(&h_new).exists());
        assert!(root.join(&keep_hash).exists());

        // Byte-budget pruning removes h_new while preserving keep_hash.
        prune(&root, 1_000_500, u64::MAX, 32, 1024, Some(&keep_hash));
        assert!(
            !root.join(&h_new).exists(),
            "over byte budget must be pruned"
        );
        assert!(root.join(&keep_hash).exists(), "active document stays kept");
    }

    #[cfg(unix)]
    #[test]
    fn pruning_does_not_date_a_folder_linked_into_the_cache() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("a".repeat(64))).unwrap();
        prune(root.path(), 1_000, 500, 32, u64::MAX, None);
        assert!(!outside.path().join(META_NAME).exists());
    }

    #[test]
    fn an_entry_from_the_future_counts_as_used_now() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("preview-cache");
        let hashes = [1u64, 2, 3].map(|n| format!("{n:064x}"));
        let [ahead, bare, later] = &hashes;
        open_document_with_hash(&root, ahead, 10, 9_000_000).unwrap();
        // No record: the folder's own time counts, long after this test's clock.
        fs::create_dir_all(root.join(bare)).unwrap();
        prune(&root, 1_000, 500, 32, u64::MAX, None);
        for hash in [ahead, bare] {
            assert_eq!(read_meta(&root.join(hash)).unwrap().touched_ms, 1_000);
        }
        // Another document is used after them, so they are the oldest and age as any other.
        open_document_with_hash(&root, later, 10, 1_400).unwrap();
        prune(&root, 1_501, 500, 32, u64::MAX, None);
        assert!(!root.join(ahead).exists());
        assert!(!root.join(bare).exists());
        assert!(root.join(later).exists());
    }

    #[test]
    fn next_missing_page_expands_outward_from_anchor() {
        let mut cached = HashSet::new();
        assert_eq!(next_missing_page(5, 8, &cached, |_| false), Some(5));
        assert_eq!(next_missing_page(5, 8, &cached, |page| page == 5), Some(6));
        cached.insert(5);
        assert_eq!(next_missing_page(5, 8, &cached, |_| false), Some(6));
        cached.insert(6);
        assert_eq!(next_missing_page(5, 8, &cached, |_| false), Some(4));
        for p in 1..=8 {
            cached.insert(p);
        }
        assert_eq!(next_missing_page(5, 8, &cached, |_| false), None);
    }

    #[test]
    fn reopening_older_schema_version_invalidates_stale_preview_jpegs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("preview-cache");
        let hash = format!("{:064x}", 0x1234u64);
        let doc_dir = root.join(&hash);
        fs::create_dir_all(&doc_dir).unwrap();
        // Write a schema v1 metadata file and a stale JPEG from the pre-R04.1 writer.
        let v1_meta = Meta {
            schema_version: 1,
            touched_ms: 1_000,
            page_count: 10,
            width: PREVIEW_WIDTH_PX,
        };
        fs::write(
            doc_dir.join(META_NAME),
            serde_json::to_vec(&v1_meta).unwrap(),
        )
        .unwrap();
        let rgba = synthetic_page_rgba(128, 166);
        let stale_jpg = encode_bgra_to_jpeg(&rgba, 128, 166).unwrap();
        let page_file = doc_dir.join("p000001.jpg");
        fs::write(&page_file, &stale_jpg).unwrap();

        let opened = open_document_with_hash(&root, &hash, 10, 2_000).unwrap();
        assert!(
            opened.pages.is_empty() && opened.jpegs.is_empty(),
            "schema v1 cached previews must be invalidated on schema bump (R04.1)"
        );
        assert!(
            !page_file.exists(),
            "stale schema v1 JPEG must be removed from disk"
        );
    }

    #[test]
    fn the_start_removes_what_versions_that_stored_protected_pages_left() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("preview-cache");
        let rgba = synthetic_page_rgba(128, 166);
        let folder = |id: u64, schema_version| {
            let hash = format!("{id:064x}");
            let opened = open_document_with_hash(&root, &hash, 10, 1_000).unwrap();
            opened.cache.write_page_bgra(1, 128, 166, &rgba).unwrap();
            let folder = root.join(hash);
            let meta = Meta {
                schema_version,
                touched_ms: 1_000,
                page_count: 10,
                width: PREVIEW_WIDTH_PX,
            };
            fs::write(folder.join(META_NAME), serde_json::to_vec(&meta).unwrap()).unwrap();
            folder
        };
        let (old, unmarked, current) = (folder(1, 2), folder(2, 2), folder(3, SCHEMA_VERSION));
        fs::remove_file(unmarked.join(META_NAME)).unwrap();
        let foreign = root.join("not-ours");
        fs::create_dir(&foreign).unwrap();

        remove_other_versions(&root);

        assert!(!old.exists() && !unmarked.exists());
        assert!(current.join("p000001.jpg").exists() && foreign.exists());
    }

    #[cfg(unix)]
    #[test]
    fn other_users_cannot_read_the_previews() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("preview-cache");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let hash = format!("{:064x}", 7u64);
        let opened = open_document_with_hash(&root, &hash, 10, 1_000).unwrap();
        let rgba = synthetic_page_rgba(128, 166);
        opened.cache.write_page_bgra(1, 128, 166, &rgba).unwrap();
        let folder = root.join(hash);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&root), mode(&folder)), (0o700, 0o700));
        for file in ["p000001.jpg", META_NAME] {
            assert_eq!(mode(&folder.join(file)), 0o600, "{file}");
        }
    }

    #[test]
    fn byte_budget_caps_active_book_during_prune_and_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("preview-cache");
        let active = format!("{:064x}", 0xaaaau64);
        let sibling = format!("{:064x}", 0xbbbbu64);
        let rgba = synthetic_page_rgba(128, 166);
        let mut opened = open_document_with_hash(&root, &active, 20, 1_000).unwrap();
        let sib = open_document_with_hash(&root, &sibling, 5, 900).unwrap();
        let one_jpg = opened.cache.write_page_bgra(1, 128, 166, &rgba).unwrap();
        let jpg_len = one_jpg.len() as u64;
        for p in 2..=6 {
            opened.cache.write_page_bgra(p, 128, 166, &rgba).unwrap();
        }
        sib.cache.write_page_bgra(1, 128, 166, &rgba).unwrap();

        // Cap total cache at meta.json + 3 page JPEGs: sibling must be evicted AND
        // active book must be trimmed back within max_bytes (R04.4).
        let meta_len = fs::metadata(root.join(&active).join(META_NAME))
            .unwrap()
            .len();
        let cap = meta_len + jpg_len * 3;
        prune(&root, 1_000, MAX_AGE_MS, MAX_DOCUMENTS, cap, Some(&active));
        assert!(!root.join(&sibling).exists(), "sibling evicted first");
        assert!(root.join(&active).exists(), "active dir kept");
        let remaining = dir_size(&root.join(&active));
        assert!(
            remaining <= cap,
            "active book must stay within byte budget: {remaining} <= {cap}"
        );

        // Live writes on DocCache also enforce max_bytes rather than growing unboundedly.
        opened.cache.max_bytes = remaining + jpg_len;
        opened
            .cache
            .stored_bytes
            .store(remaining, Ordering::Relaxed);
        assert!(opened.cache.write_page_bgra(10, 128, 166, &rgba).is_ok());
        assert!(
            opened.cache.write_page_bgra(11, 128, 166, &rgba).is_err(),
            "write past max_bytes must be refused"
        );
        assert!(opened.cache.budget_reached());
    }

    #[test]
    fn first_screen_pages_orders_current_page_first_then_reading_order() {
        assert_eq!(
            first_screen_pages(1, 158, 12),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );
        assert_eq!(
            first_screen_pages(50, 158, 12),
            vec![50, 45, 46, 47, 48, 49, 51, 52, 53, 54, 55, 56]
        );
        assert_eq!(
            first_screen_pages(158, 158, 12),
            vec![158, 147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 157]
        );
        assert_eq!(first_screen_pages(3, 5, 12), vec![3, 1, 2, 4, 5]);
        let cached: HashSet<u32> = [50, 45, 46].into_iter().collect();
        assert_eq!(
            next_missing_sidebar_page(50, 158, &cached, |_| false),
            Some(47)
        );
        assert_eq!(
            next_missing_sidebar_page(50, 158, &cached, |page| page == 47),
            Some(48)
        );
    }
}
