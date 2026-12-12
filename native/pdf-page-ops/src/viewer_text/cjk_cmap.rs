//! Predefined CJK `Type0` encoding CMaps and `CIDSystemInfo`-based `Adobe-*-UCS2`
//! Unicode extraction (when `/ToUnicode` is absent), backed by `hayro-cmap`'s
//! bundled Adobe `cmap-resources` tables (BSD-3-Clause).

use std::sync::OnceLock;

use hayro_cmap::{BfString, CMap, CMapName, CidFamily, CodespaceRange, WritingMode};
use lopdf::{Dictionary, Document, Object};

use super::pdf_helpers::resolve_object;
use super::Decline;

/// The four standard Adobe CJK CID character collections supported by ISO 32000-1
/// §9.10.2(c) (`Adobe-{GB1,CNS1,Japan1,Korea1}-UCS2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AdobeCjkCollection {
    Gb1,
    Cns1,
    Japan1,
    Korea1,
}

impl AdobeCjkCollection {
    fn from_cid_family(family: &CidFamily) -> Option<Self> {
        match family {
            CidFamily::AdobeGB1 => Some(Self::Gb1),
            CidFamily::AdobeCNS1 => Some(Self::Cns1),
            CidFamily::AdobeJapan1 => Some(Self::Japan1),
            CidFamily::AdobeKorea1 => Some(Self::Korea1),
            CidFamily::AdobeIdentity | CidFamily::Custom { .. } => None,
        }
    }

    fn ucs2_cmap_name(self) -> CMapName<'static> {
        match self {
            Self::Gb1 => CMapName::AdobeGb1Ucs2,
            Self::Cns1 => CMapName::AdobeCns1Ucs2,
            Self::Japan1 => CMapName::AdobeJapan1Ucs2,
            Self::Korea1 => CMapName::AdobeKorea1Ucs2,
        }
    }

    /// Maps a CID in this Adobe CJK collection to Unicode via its bundled
    /// `Adobe-{Ordering}-UCS2` reverse CMap.
    pub(super) fn lookup_unicode(self, cid: u16) -> Option<String> {
        let cached = load_cached_cmap(self.ucs2_cmap_name())?;
        match cached.cmap.lookup_bf_string(u32::from(cid))? {
            BfString::Char(ch) => Some(ch.to_string()),
            BfString::String(text) if !text.is_empty() => Some(text),
            BfString::String(_) => None,
        }
    }
}

/// A missing or custom collection provides no Unicode. A malformed
/// dictionary is a structural error, even when /ActualText supplies the words.
pub(super) fn parse_cid_system_info_collection(
    document: &Document,
    descendant: &Dictionary,
) -> Result<Option<AdobeCjkCollection>, Decline> {
    let Ok(raw) = descendant.get(b"CIDSystemInfo") else {
        return Ok(None);
    };
    let (_, info) = resolve_object(document, raw).ok_or(Decline::UnsupportedEncoding)?;
    if matches!(info, Object::Null) {
        return Ok(None);
    }
    let dict = info.as_dict().map_err(|_| Decline::UnsupportedEncoding)?;
    let read = |key: &[u8]| {
        let (_, value) = dict
            .get(key)
            .ok()
            .and_then(|v| resolve_object(document, v))
            .ok_or(Decline::UnsupportedEncoding)?;
        crate::annotations::pdf_string_to_text(value).ok_or(Decline::UnsupportedEncoding)
    };
    Ok(
        match (read(b"Registry")?.as_str(), read(b"Ordering")?.as_str()) {
            ("Adobe", "GB1") => Some(AdobeCjkCollection::Gb1),
            ("Adobe", "CNS1") => Some(AdobeCjkCollection::Cns1),
            ("Adobe", "Japan1") => Some(AdobeCjkCollection::Japan1),
            ("Adobe", "Korea1") => Some(AdobeCjkCollection::Korea1),
            _ => None,
        },
    )
}

/// Returns `true` if `base_font` (ignoring any 6-letter subset tag) matches a
/// standard Latin font family for which PDF.js overrides `toUnicode` on
/// `CIDFontType2` + `Identity-*` fonts.
pub(super) fn is_standard_latin_cid_override_name(base_font: &[u8]) -> bool {
    let Ok(raw) = std::str::from_utf8(base_font) else {
        return false;
    };
    let stripped = match raw.as_bytes() {
        [a, b, c, d, e, f, b'+', ..]
            if [a, b, c, d, e, f].iter().all(|ch| ch.is_ascii_uppercase()) =>
        {
            &raw[7..]
        }
        _ => raw,
    };
    let normalized: String = stripped
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    matches!(
        normalized.as_str(),
        "courier"
            | "courierbold"
            | "courierboldoblique"
            | "courieroblique"
            | "couriernew"
            | "couriernewbold"
            | "couriernewbolditalic"
            | "couriernewitalic"
            | "helvetica"
            | "helveticabold"
            | "helveticaboldoblique"
            | "helveticaoblique"
            | "arial"
            | "arialmt"
            | "arialbold"
            | "arialboldmt"
            | "arialitalic"
            | "arialitalicmt"
            | "arialbolditalic"
            | "arialbolditalicmt"
            | "arialblack"
            | "times"
            | "timesroman"
            | "timesbold"
            | "timesitalic"
            | "timesbolditalic"
            | "timesnewroman"
            | "timesnewromanpsmt"
            | "timesnewromanpsboldmt"
            | "timesnewromanpsitalicmt"
            | "timesnewromanpsbolditalicmt"
            | "timesnewromanbold"
            | "timesnewromanitalic"
            | "timesnewromanbolditalic"
            | "symbol"
            | "symbolmt"
            | "zapfdingbats"
            | "calibri"
            | "calibribold"
            | "calibriitalic"
            | "calibribolditalic"
            | "trebuchetms"
            | "trebuchetmsbold"
            | "trebuchetmsitalic"
            | "trebuchetmsbolditalic"
            | "tahoma"
            | "tahomabold"
            | "verdana"
            | "verdanabold"
            | "verdanaitalic"
            | "verdanabolditalic"
    )
}

/// Number of cached non-Identity predefined CMaps in `hayro-cmap`
/// (59 encoding CMaps + 4 `Adobe-*-UCS2` reverse CMaps).
const PREDEFINED_CACHE_LEN: usize = 63;

fn predefined_encoding_slot(name: CMapName<'_>) -> Option<usize> {
    Some(match name {
        CMapName::N83pvRksjH => 0,
        CMapName::N90msRksjH => 1,
        CMapName::N90msRksjV => 2,
        CMapName::N90mspRksjH => 3,
        CMapName::N90mspRksjV => 4,
        CMapName::N90pvRksjH => 5,
        CMapName::AddRksjH => 6,
        CMapName::AddRksjV => 7,
        CMapName::B5pcH => 8,
        CMapName::B5pcV => 9,
        CMapName::CnsEucH => 10,
        CMapName::CnsEucV => 11,
        CMapName::ETenB5H => 12,
        CMapName::ETenB5V => 13,
        CMapName::ETenmsB5H => 14,
        CMapName::ETenmsB5V => 15,
        CMapName::EucH => 16,
        CMapName::EucV => 17,
        CMapName::ExtRksjH => 18,
        CMapName::ExtRksjV => 19,
        CMapName::GbEucH => 20,
        CMapName::GbEucV => 21,
        CMapName::GbkEucH => 22,
        CMapName::GbkEucV => 23,
        CMapName::Gbk2kH => 24,
        CMapName::Gbk2kV => 25,
        CMapName::GbkpEucH => 26,
        CMapName::GbkpEucV => 27,
        CMapName::GbpcEucH => 28,
        CMapName::GbpcEucV => 29,
        CMapName::H => 30,
        CMapName::HKscsB5H => 31,
        CMapName::HKscsB5V => 32,
        CMapName::KscEucH => 33,
        CMapName::KscEucV => 34,
        CMapName::KscmsUhcH => 35,
        CMapName::KscmsUhcHwH => 36,
        CMapName::KscmsUhcHwV => 37,
        CMapName::KscmsUhcV => 38,
        CMapName::KscpcEucH => 39,
        CMapName::UniCnsUcs2H => 40,
        CMapName::UniCnsUcs2V => 41,
        CMapName::UniCnsUtf16H => 42,
        CMapName::UniCnsUtf16V => 43,
        CMapName::UniGbUcs2H => 44,
        CMapName::UniGbUcs2V => 45,
        CMapName::UniGbUtf16H => 46,
        CMapName::UniGbUtf16V => 47,
        CMapName::UniJisUcs2H => 48,
        CMapName::UniJisUcs2HwH => 49,
        CMapName::UniJisUcs2HwV => 50,
        CMapName::UniJisUcs2V => 51,
        CMapName::UniJisUtf16H => 52,
        CMapName::UniJisUtf16V => 53,
        CMapName::UniKsUcs2H => 54,
        CMapName::UniKsUcs2V => 55,
        CMapName::UniKsUtf16H => 56,
        CMapName::UniKsUtf16V => 57,
        CMapName::V => 58,
        CMapName::AdobeCns1Ucs2
        | CMapName::AdobeGb1Ucs2
        | CMapName::AdobeJapan1Ucs2
        | CMapName::AdobeKorea1Ucs2
        | CMapName::IdentityH
        | CMapName::IdentityV
        | CMapName::Custom(_) => return None,
    })
}

fn predefined_cache_slot(name: CMapName<'_>) -> Option<usize> {
    if let Some(slot) = predefined_encoding_slot(name) {
        return Some(slot);
    }
    match name {
        CMapName::AdobeCns1Ucs2 => Some(59),
        CMapName::AdobeGb1Ucs2 => Some(60),
        CMapName::AdobeJapan1Ucs2 => Some(61),
        CMapName::AdobeKorea1Ucs2 => Some(62),
        _ => None,
    }
}

/// Returns `true` if `name` is one of the 59 predefined Adobe CJK encoding CMaps
/// bundled in `hayro-cmap` (excluding `Identity-H`/`Identity-V` and `Adobe-*-UCS2`).
pub(super) fn is_predefined_cjk_encoding_name(name: &[u8]) -> bool {
    predefined_encoding_slot(CMapName::from_bytes(name)).is_some()
}

struct CachedPredefinedCMap {
    cmap: CMap,
    codespace_ranges: Vec<CodespaceRange>,
    vertical: bool,
    collection: Option<AdobeCjkCollection>,
}

fn load_cached_cmap(name: CMapName<'_>) -> Option<&'static CachedPredefinedCMap> {
    static CACHE: [OnceLock<Option<CachedPredefinedCMap>>; PREDEFINED_CACHE_LEN] =
        [const { OnceLock::new() }; PREDEFINED_CACHE_LEN];

    let slot = predefined_cache_slot(name)?;
    CACHE[slot]
        .get_or_init(|| {
            let raw = hayro_cmap::load_embedded(name)?;
            let cmap = CMap::parse(raw, hayro_cmap::load_embedded)?;
            let codespace_ranges = resolve_codespace_ranges(&cmap);
            let vertical = resolve_writing_mode(&cmap) == WritingMode::Vertical;
            let collection = resolve_collection(&cmap);
            Some(CachedPredefinedCMap {
                cmap,
                codespace_ranges,
                vertical,
                collection,
            })
        })
        .as_ref()
}

fn resolve_codespace_ranges(cmap: &CMap) -> Vec<CodespaceRange> {
    let mut current = Some(cmap);
    while let Some(c) = current {
        let ranges = c.codespace_ranges();
        if !ranges.is_empty() {
            return ranges.to_vec();
        }
        current = c.base();
    }
    Vec::new()
}

fn resolve_writing_mode(cmap: &CMap) -> WritingMode {
    let mut current = Some(cmap);
    while let Some(c) = current {
        if let Some(mode) = c.metadata().writing_mode {
            return mode;
        }
        current = c.base();
    }
    WritingMode::Horizontal
}

fn resolve_collection(cmap: &CMap) -> Option<AdobeCjkCollection> {
    let mut current = Some(cmap);
    while let Some(c) = current {
        if let Some(cc) = c.metadata().character_collection.as_ref() {
            if let Some(collection) = AdobeCjkCollection::from_cid_family(&cc.family) {
                return Some(collection);
            }
        }
        current = c.base();
    }
    None
}

/// Handle to a cached predefined CJK encoding CMap from `hayro-cmap`.
#[derive(Clone, Copy)]
pub(super) struct PredefinedCjkCMap {
    cached: &'static CachedPredefinedCMap,
    collection: AdobeCjkCollection,
}

impl std::fmt::Debug for PredefinedCjkCMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PredefinedCjkCMap")
            .field("vertical", &self.cached.vertical)
            .field("collection", &self.collection)
            .finish()
    }
}

impl PredefinedCjkCMap {
    /// Loads a predefined CJK encoding CMap by its PDF `/Encoding` name.
    pub(super) fn load(name: &[u8]) -> Option<Self> {
        let cmap_name = CMapName::from_bytes(name);
        predefined_encoding_slot(cmap_name)?;
        let cached = load_cached_cmap(cmap_name)?;
        let collection = cached.collection?;
        if cached.codespace_ranges.is_empty() {
            return None;
        }
        Some(Self { cached, collection })
    }

    pub(super) fn is_vertical(&self) -> bool {
        self.cached.vertical
    }

    pub(super) fn collection(&self) -> AdobeCjkCollection {
        self.collection
    }

    /// Reads the next character code from `bytes[offset..]` using the CMap's
    /// codespace ranges (1..=4 bytes, byte-by-byte bounds per ISO 32000-1
    /// §9.7.6.2) and resolves it strictly through `cid_ranges` (ignoring
    /// `notdef_ranges` so unmapped/control codes fail closed, matching PDF.js).
    pub(super) fn decode_next(
        &self,
        bytes: &[u8],
        offset: usize,
    ) -> Result<(u32, u16, usize), Decline> {
        let remaining = bytes.len().saturating_sub(offset);
        for byte_len in 1u8..=4u8 {
            let len = usize::from(byte_len);
            if len > remaining {
                break;
            }
            let slice = &bytes[offset..offset + len];
            if self
                .cached
                .codespace_ranges
                .iter()
                .any(|range| matches_codespace(range, slice))
            {
                let mut code = 0u32;
                for &b in slice {
                    code = (code << 8) | u32::from(b);
                }
                let cid = lookup_cid_strict(&self.cached.cmap, code, byte_len)
                    .ok_or(Decline::UnmappedCharacterCode)?;
                return Ok((code, cid, len));
            }
        }
        Err(Decline::MalformedOperator)
    }
}

fn matches_codespace(range: &CodespaceRange, slice: &[u8]) -> bool {
    let n = usize::from(range.byte_len());
    if slice.len() != n {
        return false;
    }
    let low = range.low();
    let high = range.high();
    for (idx, &b) in slice.iter().enumerate() {
        let shift = (n - 1 - idx) * 8;
        let lo_b = ((low >> shift) & 0xFF) as u8;
        let hi_b = ((high >> shift) & 0xFF) as u8;
        if b < lo_b || b > hi_b {
            return false;
        }
    }
    true
}

fn lookup_cid_strict(cmap: &CMap, code: u32, byte_len: u8) -> Option<u16> {
    let mut current = Some(cmap);
    while let Some(c) = current {
        let ranges = c.cid_ranges(byte_len);
        if let Ok(idx) = ranges.binary_search_by(|r| {
            if code < r.start() {
                std::cmp::Ordering::Greater
            } else if code > r.end() {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        }) {
            let entry = &ranges[idx];
            let cid = entry.cid_start().checked_add(code - entry.start())?;
            return u16::try_from(cid).ok();
        }
        current = c.base();
    }
    None
}

#[cfg(test)]
pub(super) const ALL_PREDEFINED_CJK_ENCODING_NAMES: &[&[u8]] = &[
    b"83pv-RKSJ-H",
    b"90ms-RKSJ-H",
    b"90ms-RKSJ-V",
    b"90msp-RKSJ-H",
    b"90msp-RKSJ-V",
    b"90pv-RKSJ-H",
    b"Add-RKSJ-H",
    b"Add-RKSJ-V",
    b"B5pc-H",
    b"B5pc-V",
    b"CNS-EUC-H",
    b"CNS-EUC-V",
    b"ETen-B5-H",
    b"ETen-B5-V",
    b"ETenms-B5-H",
    b"ETenms-B5-V",
    b"EUC-H",
    b"EUC-V",
    b"Ext-RKSJ-H",
    b"Ext-RKSJ-V",
    b"GB-EUC-H",
    b"GB-EUC-V",
    b"GBK-EUC-H",
    b"GBK-EUC-V",
    b"GBK2K-H",
    b"GBK2K-V",
    b"GBKp-EUC-H",
    b"GBKp-EUC-V",
    b"GBpc-EUC-H",
    b"GBpc-EUC-V",
    b"H",
    b"HKscs-B5-H",
    b"HKscs-B5-V",
    b"KSC-EUC-H",
    b"KSC-EUC-V",
    b"KSCms-UHC-H",
    b"KSCms-UHC-HW-H",
    b"KSCms-UHC-HW-V",
    b"KSCms-UHC-V",
    b"KSCpc-EUC-H",
    b"UniCNS-UCS2-H",
    b"UniCNS-UCS2-V",
    b"UniCNS-UTF16-H",
    b"UniCNS-UTF16-V",
    b"UniGB-UCS2-H",
    b"UniGB-UCS2-V",
    b"UniGB-UTF16-H",
    b"UniGB-UTF16-V",
    b"UniJIS-UCS2-H",
    b"UniJIS-UCS2-HW-H",
    b"UniJIS-UCS2-HW-V",
    b"UniJIS-UCS2-V",
    b"UniJIS-UTF16-H",
    b"UniJIS-UTF16-V",
    b"UniKS-UCS2-H",
    b"UniKS-UCS2-V",
    b"UniKS-UTF16-H",
    b"UniKS-UTF16-V",
    b"V",
];
