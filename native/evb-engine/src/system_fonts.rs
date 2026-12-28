//! Installed fonts for PDF text whose font the file does not carry.
//!
//! The engine resolves missing forms lazily, outside the desktop process.
//! Only the filenames below can be opened.

use evb_pdf_tile::{set_system_fonts, CjkCollection, SystemFont, SystemFontQuery, SystemGlyph};
use std::{
    cmp::Reverse,
    collections::HashMap,
    env,
    fs::File,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};
use Script::{Alphabetic, Any, Japanese, Korean, SimplifiedChinese, TraditionalChinese};

/// Lends the installed fonts to every page that this process draws.
pub fn install() {
    set_system_fonts(Arc::new(find));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Script {
    Alphabetic,
    Japanese,
    SimplifiedChinese,
    TraditionalChinese,
    Korean,
    /// Signs and rare characters. Asked last.
    Any,
}

const BOLD: u8 = 1;
const ITALIC: u8 = 2;

/// The file name in lower case, the start of the PostScript name of the font in
/// it (needed only in a collection), and the style.
type Face = (&'static str, &'static str, u8);

struct Family {
    script: Script,
    serif: bool,
    mono: bool,
    /// Starts of the names that ask for this family, without spaces and signs.
    names: &'static [&'static str],
    faces: &'static [Face],
}

// The suffixes for regular, bold, italic and bold italic differ between
// packages. Some Windows families also ship under a longer name on macOS.
macro_rules! latin {
    ($style:ident, $names:expr => $base:literal, $reg:literal, $bold:literal, $italic:literal, $both:literal $(, $mac:literal)?) => {
        Family {
            mono: matches!(LatinStyle::$style, LatinStyle::Mono),
            script: Alphabetic, serif: matches!(LatinStyle::$style, LatinStyle::Serif),
            names: $names, faces: &[
                (concat!($base, $reg, ".ttf"), "", 0),
                (concat!($base, $bold, ".ttf"), "", BOLD),
                (concat!($base, $italic, ".ttf"), "", ITALIC),
                (concat!($base, $both, ".ttf"), "", BOLD | ITALIC),
                $((concat!($mac, ".ttf"), "", 0),
                  (concat!($mac, " bold.ttf"), "", BOLD),
                  (concat!($mac, " italic.ttf"), "", ITALIC),
                  (concat!($mac, " bold italic.ttf"), "", BOLD | ITALIC),)?
            ]
        }
    };
}

enum LatinStyle {
    Serif,
    Sans,
    Mono,
}

// Single-face files need no PostScript selector.
macro_rules! files {
    ($script:ident, $serif:literal, $names:expr => [$($regular:literal),+] $(bold [$($bold:literal),+])?) => {
        collection!($script, $serif, $names =>
            $(($regular, "", 0),)+
            $($(($bold, "", BOLD),)+)?
        )
    };
}

// The PostScript name selects a face inside a collection.
macro_rules! collection {
    ($script:ident, $serif:literal, $names:expr => $($face:expr),+ $(,)?) => {
        Family { script: $script, serif: $serif, mono: false, names: $names, faces: &[$($face),+] }
    };
}

// Noto packages the same regional faces as individual files, collections
// and variable collections. Source Han uses K and HC for Korean and Hong Kong.
macro_rules! noto_cjk {
    ($script:ident, $serif:literal, $style:literal, $title:literal, $region:literal, $han:literal) => {
        collection!($script, $serif, &[
            concat!("noto", $style, "cjk", $region), concat!("noto", $style, $region),
            concat!("sourcehan", $style, $han), concat!("sourcehan", $style, $region),
            concat!("sourcehan", $style),
        ] =>
            (concat!("noto", $style, "cjk-regular.ttc"), concat!("Noto", $title, "CJK", $region), 0),
            (concat!("noto", $style, "cjk-bold.ttc"), concat!("Noto", $title, "CJK", $region), BOLD),
            (concat!("noto", $style, "cjk", $region, "-regular.otf"), "", 0),
            (concat!("noto", $style, "cjk", $region, "-bold.otf"), "", BOLD),
            (concat!("noto", $style, "cjk-vf.ttc"), concat!("Noto", $title, "CJK", $region), 0),
        )
    };
}

/// In the order of preference within one script and style.
const FAMILIES: &[Family] = &[
    latin!(Serif, &["timesnewroman", "times"] => "times", "", "bd", "i", "bi", "times new roman"),
    latin!(Serif, &["liberationserif"] =>
        "liberationserif", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["georgia"] => "georgia", "", "b", "i", "z", "georgia"),
    collection!(Alphabetic, true, &["cambria"] =>
        ("cambria.ttc", "Cambria", 0), ("cambriab.ttf", "", BOLD), ("cambriai.ttf", "", ITALIC),
        ("cambriaz.ttf", "", BOLD | ITALIC)),
    latin!(Serif, &["notoserif"] => "notoserif", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["dejavuserif"] => "dejavuserif", "", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["freeserif"] => "freeserif", "", "bold", "italic", "bolditalic"),
    latin!(Sans, &["arial", "helvetica"] => "arial", "", "bd", "i", "bi", "arial"),
    latin!(Sans, &["liberationsans"] =>
        "liberationsans", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Sans, &["calibri"] => "calibri", "", "b", "i", "z"),
    latin!(Sans, &["verdana"] => "verdana", "", "b", "i", "z", "verdana"),
    collection!(Alphabetic, false, &["tahoma"] =>
        ("tahoma.ttf", "", 0), ("tahomabd.ttf", "", BOLD), ("tahoma bold.ttf", "", BOLD)),
    latin!(Sans, &["notosans"] => "notosans", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Sans, &["dejavusans"] => "dejavusans", "", "-bold", "-oblique", "-boldoblique"),
    latin!(Sans, &["freesans"] => "freesans", "", "bold", "oblique", "boldoblique"),
    latin!(Mono, &["couriernew", "courier"] => "cour", "", "bd", "i", "bi", "courier new"),
    latin!(Mono, &["liberationmono"] =>
        "liberationmono", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Mono, &["dejavusansmono"] => "dejavusansmono", "", "-bold", "-oblique", "-boldoblique"),
    latin!(Mono, &["freemono"] => "freemono", "", "bold", "oblique", "boldoblique"),
    files!(Japanese, true, &["msmincho", "mspmincho", "heiseimin", "kozmin", "ryumin"] =>
        ["msmincho.ttc"]),
    files!(Japanese, true, &["yumin"] => ["yumin.ttf"] bold ["yumindb.ttf"]),
    collection!(Japanese, true, &["hiramin", "hiraginomin"] =>
        ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W3", 0), ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W6", BOLD)),
    noto_cjk!(Japanese, true, "serif", "Serif", "jp", "jp"),
    files!(Japanese, true, &["ipamincho", "ipaexmincho", "takaomincho"] =>
        ["ipaexm.ttf", "ipam.ttf", "takaomincho.ttf", "fonts-japanese-mincho.ttf"]),
    files!(Japanese, false, &["msgothic", "mspgothic", "msuigothic", "heiseikaku", "kozgo", "gothicbbb"] =>
        ["msgothic.ttc"]),
    files!(Japanese, false, &["yugothic", "yugo"] =>
        ["yugothr.ttc", "yugothm.ttc"] bold ["yugothb.ttc"]),
    files!(Japanese, false, &["meiryo"] => ["meiryo.ttc"] bold ["meiryob.ttc"]),
    files!(Japanese, false, &["hirakaku", "hiraginosans", "hiraginokaku"] =>
        ["ヒラギノ角ゴシック w3.ttc"] bold ["ヒラギノ角ゴシック w6.ttc"]),
    noto_cjk!(Japanese, false, "sans", "Sans", "jp", "jp"),
    files!(Japanese, false, &["ipagothic", "ipaexgothic", "takaogothic", "vlgothic"] =>
        ["ipaexg.ttf", "ipag.ttf", "takaogothic.ttf", "vl-gothic-regular.ttf", "fonts-japanese-gothic.ttf"]),
    files!(SimplifiedChinese, true, &["simsun", "nsimsun", "stsong", "fangsong", "stfangsong"] =>
        ["simsun.ttc"]),
    collection!(SimplifiedChinese, true, &["stsongti", "songti", "stsongtisc", "songtisc"] =>
        ("songti.ttc", "STSongti-SC-Regular", 0), ("songti.ttc", "STSongti-SC-Bold", BOLD)),
    noto_cjk!(SimplifiedChinese, true, "serif", "Serif", "sc", "sc"),
    files!(SimplifiedChinese, true, &["umingcn", "arplumingcn"] => ["uming.ttc"]),
    files!(SimplifiedChinese, false, &["simhei"] => ["simhei.ttf"]),
    collection!(SimplifiedChinese, false, &["stheiti", "stheitisc", "heitisc"] =>
        ("stheiti light.ttc", "STHeitiSC", 0), ("stheiti medium.ttc", "STHeitiSC", BOLD)),
    files!(SimplifiedChinese, false, &["microsoftyahei", "msyh"] =>
        ["msyh.ttc"] bold ["msyhbd.ttc"]),
    collection!(SimplifiedChinese, false, &["hiraginosansgb"] =>
        ("hiragino sans gb.ttc", "HiraginoSansGB-W3", 0),
        ("hiragino sans gb.ttc", "HiraginoSansGB-W6", BOLD)),
    noto_cjk!(SimplifiedChinese, false, "sans", "Sans", "sc", "sc"),
    files!(SimplifiedChinese, false, &["wenquanyi"] => ["wqy-microhei.ttc", "wqy-zenhei.ttc"]),
    files!(TraditionalChinese, true, &["mingliu", "pmingliu", "lisong", "msung"] =>
        ["mingliu.ttc"]),
    collection!(TraditionalChinese, true, &["stsongti", "songti", "stsongtitc", "songtitc"] =>
        ("songti.ttc", "STSongti-TC-Regular", 0), ("songti.ttc", "STSongti-TC-Bold", BOLD)),
    noto_cjk!(TraditionalChinese, true, "serif", "Serif", "tc", "tc"),
    noto_cjk!(TraditionalChinese, true, "serif", "Serif", "hk", "hc"),
    files!(TraditionalChinese, false, &["microsoftjhenghei", "msjh", "mhei"] =>
        ["msjh.ttc"] bold ["msjhbd.ttc"]),
    collection!(TraditionalChinese, false, &["stheiti", "stheititc", "heititc"] =>
        ("stheiti light.ttc", "STHeitiTC", 0), ("stheiti medium.ttc", "STHeitiTC", BOLD)),
    noto_cjk!(TraditionalChinese, false, "sans", "Sans", "tc", "tc"),
    noto_cjk!(TraditionalChinese, false, "sans", "Sans", "hk", "hc"),
    files!(Korean, true, &["batang", "gungsuh", "applemyungjo", "hysmyeongjo", "nanummyeongjo"] =>
        ["batang.ttc", "applemyungjo.ttf", "nanummyeongjo.ttf"] bold ["nanummyeongjobold.ttf"]),
    noto_cjk!(Korean, true, "serif", "Serif", "kr", "k"),
    collection!(Korean, false, &["malgungothic", "gulim", "dotum", "applesdgothic", "nanumgothic", "hygothic"] =>
        ("malgun.ttf", "", 0), ("malgunbd.ttf", "", BOLD), ("gulim.ttc", "", 0),
        ("applesdgothicneo.ttc", "AppleSDGothicNeo-Regular", 0),
        ("applesdgothicneo.ttc", "AppleSDGothicNeo-Bold", BOLD), ("nanumgothic.ttf", "", 0),
        ("nanumgothicbold.ttf", "", BOLD)),
    noto_cjk!(Korean, false, "sans", "Sans", "kr", "k"),
    collection!(Any, false, &["arialunicode"] =>
        ("arialuni.ttf", "", 0), ("arial unicode.ttf", "", 0)),
    files!(Any, false, &["segoeui"] => ["segoeui.ttf"]),
    files!(Any, false, &[] => ["seguisym.ttf", "apple symbols.ttf", "leelawui.ttf",
        "thonburi.ttc", "notosansthai-regular.ttf", "notosanshebrew-regular.ttf",
        "notosansarmenian-regular.ttf", "notosansgeorgian-regular.ttf",
        "notosanssymbols2-regular.ttf", "notosansmath-regular.ttf", "simsunb.ttf",
        "mingliub.ttc", "droidsansfallbackfull.ttf"]),
];

type Form = (char, Option<char>, bool);
type Style = (String, Option<CjkCollection>, Script, bool, bool, u8);
type Matches = (Vec<(Face, bool)>, HashMap<Form, Option<SystemGlyph>>);

#[derive(Default)]
struct Resolver {
    files: HashMap<&'static str, Option<Arc<Vec<u8>>>>,
    faces: HashMap<(Face, bool), Option<SystemFont>>,
    orders: HashMap<Style, Matches>,
}

fn style_key(query: &SystemFontQuery) -> Style {
    let raw = &query.name;
    let name = raw.splitn(2, |c| *c == b'+').last().unwrap_or_default();
    let name: String = name
        .iter()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| char::from(c.to_ascii_lowercase()))
        .collect();
    let style = u8::from(query.bold) | (u8::from(query.italic) * ITALIC);
    let script = scripts(query, &name, None)[0];
    let serif = serif_by_words(raw, &name).unwrap_or(query.serif);
    let pitch = query.fixed_pitch;
    (name, query.collection, script, pitch, serif, style)
}

fn find(query: &SystemFontQuery) -> Option<SystemGlyph> {
    static CACHE: LazyLock<Mutex<Resolver>> = LazyLock::new(Default::default);
    static PATHS: LazyLock<HashMap<String, PathBuf>> =
        LazyLock::new(|| bounded(|| discover(folders(), 20_000)).unwrap_or_default());
    let paths = LazyLock::force(&PATHS);
    let key = style_key(query);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Resolver {
        files,
        faces,
        orders,
    } = &mut *cache;
    if orders.len() >= 32 && !orders.contains_key(&key) {
        orders.clear();
    }
    let (candidates, forms) = orders.entry(key).or_insert_with_key(|key| {
        // Prefer the exact style, then regular before adding a different emphasis.
        let styles = [[0, 1, 2, 3], [1, 0, 3, 2], [2, 0, 3, 1], [3, 1, 0, 2]];
        let mut candidates = Vec::new();
        for family in ranked(query, &key.0, key.4) {
            let uncertain = query.collection.is_some() && family.script != key.2;
            for wanted in styles[usize::from(key.5)] {
                for &face in family.faces {
                    if face.2 == wanted && paths.contains_key(face.0) {
                        candidates.push((face, uncertain));
                    }
                }
            }
        }
        (candidates, HashMap::new())
    });
    let form = (query.character, query.selector, query.vertical);
    if forms.len() >= 512 && !forms.contains_key(&form) {
        forms.clear();
    }
    forms
        .entry(form)
        .or_insert_with(|| {
            candidates.iter().find_map(|&(face, uncertain)| {
                let font = faces.entry((face, query.bold)).or_insert_with(|| {
                    let used = files.values().flatten().map(|b| b.len()).sum::<usize>();
                    let data = files.entry(face.0).or_insert_with(|| {
                        let path = paths[face.0].clone();
                        bounded(move || read_font(path, (96 << 20) - used))?.map(Arc::new)
                    });
                    SystemFont::new(data.clone()?, face.1, if query.bold { 700. } else { 400. })
                });
                let mut glyph = font.as_ref()?.resolve(query)?;
                glyph.uncertain = uncertain;
                Some(glyph)
            })
        })
        .clone()
}

// One failed deadline disables further disk reads, even for a hung home mount.
fn bounded<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STALLED: AtomicBool = AtomicBool::new(false);
    if STALLED.load(Ordering::Relaxed) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || tx.send(read()))
        .ok()?;
    // Allow one scheduler bandwidth period even if the worker starts throttled.
    rx.recv_timeout(std::time::Duration::from_millis(100))
        .inspect_err(|_| STALLED.store(true, Ordering::Relaxed))
        .ok()
}

fn read_font(path: PathBuf, remaining: usize) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=remaining.min(32 << 20) as u64).contains(&meta.len()) {
        return None;
    }
    let mut bytes = vec![0; meta.len() as usize];
    #[cfg(unix)]
    std::thread::scope(|scope| {
        use std::os::unix::fs::FileExt;
        let chunk = bytes.len().div_ceil(4).max(4 << 20);
        let (first, rest) = bytes.split_at_mut(chunk.min(meta.len() as usize));
        let mut jobs = Vec::new();
        for (i, part) in rest.chunks_mut(chunk).enumerate() {
            let source = &file;
            let read = move || source.read_exact_at(part, ((i + 1) * chunk) as u64);
            jobs.push(std::thread::Builder::new().spawn_scoped(scope, read).ok()?);
        }
        file.read_exact_at(first, 0).ok()?;
        jobs.into_iter().try_for_each(|job| job.join().ok()?.ok())
    })?;
    #[cfg(not(unix))]
    std::io::Read::read_exact(&mut &file, &mut bytes).ok()?;
    Some(bytes)
}

fn ranked(query: &SystemFontQuery, name: &str, serif: bool) -> Vec<&'static Family> {
    // A collection can contain several faces covering exactly the same Han
    // characters. Without CIDSystemInfo, the longest prefix gives the region
    // (e.g. STSongti-TC rather than STSong). Equal matches keep table order.
    let prefix = |family: &Family| {
        family
            .names
            .iter()
            .filter(|start| name.starts_with(**start))
            .map(|start| start.len())
            .max()
    };
    let named = FAMILIES
        .iter()
        .filter_map(|family| Some((Reverse(prefix(family)?), family)))
        .min_by_key(|(length, _)| *length)
        .map(|(_, family)| family);
    let region = named
        .map(|family| family.script)
        .filter(|script| !matches!(script, Alphabetic | Any));
    let scripts = scripts(query, name, region);
    // The name tells the style better than the flags, which many files set wrong.
    let serif = named.map_or(serif, |family| family.serif);
    let mut families: Vec<_> = FAMILIES.iter().collect();
    families.sort_by_cached_key(|family| {
        let script = scripts.iter().position(|script| *script == family.script);
        let mono = family.script == Alphabetic && family.mono != query.fixed_pitch;
        let other_region =
            (query.collection.is_some() || region.is_some()) && family.script != scripts[0];
        (
            other_region,
            Reverse(prefix(family)),
            script,
            mono,
            family.serif != serif,
        )
    });
    families
}

/// The style that a word in the font name tells, in the encodings of Windows too.
fn serif_by_words(raw: &[u8], name: &str) -> Option<bool> {
    const MINCHO: &[u8] = b"\x96\xBE\x92\xA9";
    const GOTHIC: &[u8] = b"\x83S\x83V\x83b\x83N";
    const SONG: &[u8] = b"\xCB\xCE\xCC\xE5";
    const FANG_SONG: &[u8] = b"\xB7\xC2\xCB\xCE";
    const HEI: &[u8] = b"\xBA\xDA\xCC\xE5";

    let written = |words: &[&[u8]]| {
        words
            .iter()
            .any(|word| raw.windows(word.len()).any(|part| part == *word))
    };
    let named = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if written(&[GOTHIC, HEI]) || named(&["gothic", "sans", "kaku", "yahei", "dotum"]) {
        Some(false)
    } else if written(&[MINCHO, SONG, FANG_SONG])
        || named(&[
            "mincho", "ming", "song", "batang", "myungjo", "roman", "serif",
        ])
    {
        Some(true)
    } else {
        None
    }
}

/// The scripts to try, for the language of the font and then for the character.
fn scripts(query: &SystemFontQuery, name: &str, region: Option<Script>) -> [Script; 6] {
    let is_named = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let first = match query.collection {
        Some(CjkCollection::Japanese) => Japanese,
        Some(CjkCollection::SimplifiedChinese) => SimplifiedChinese,
        Some(CjkCollection::TraditionalChinese) => TraditionalChinese,
        Some(CjkCollection::Korean) => Korean,
        None => region.unwrap_or_else(|| match query.character {
            '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF61}'..='\u{FF9F}' => Japanese,
            '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7FF}' => Korean,
            '\u{3100}'..='\u{312F}' => TraditionalChinese,
            '\u{2E80}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF00}'..='\u{FFEF}'
            | '\u{20000}'..='\u{3FFFF}' => {
                if is_named(&[
                    "mincho", "meiryo", "hiragino", "hirakaku", "hiramin", "yugo",
                ]) {
                    Japanese
                } else if is_named(&["mingliu", "jhenghei"]) {
                    TraditionalChinese
                } else if is_named(&["batang", "gulim", "dotum", "malgun", "myungjo"]) {
                    Korean
                } else {
                    SimplifiedChinese
                }
            }
            '\u{10000}'.. if name.starts_with("wingdings") => Any,
            _ => Alphabetic,
        }),
    };
    let mut order = [
        SimplifiedChinese,
        Japanese,
        TraditionalChinese,
        Korean,
        Alphabetic,
        Any,
    ];
    if first == Alphabetic {
        order.rotate_right(2);
    } else if let Some(index) = order.iter().position(|script| *script == first) {
        order[..=index].rotate_right(1);
    }
    order
}

fn discover(roots: Vec<PathBuf>, limit: usize) -> HashMap<String, PathBuf> {
    let wanted: std::collections::HashSet<_> = FAMILIES
        .iter()
        .flat_map(|f| f.faces.iter().map(|face| face.0))
        .collect();
    let mut files = HashMap::new();
    for root in roots {
        let mut left = limit;
        let mut pending = vec![(root, 0)];
        while let Some((folder, depth)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(folder) else {
                continue;
            };
            let mut entries: Vec<_> = entries.take(left + 1).flatten().collect();
            if entries.len() > left {
                break;
            }
            left -= entries.len();
            entries.sort_by_cached_key(|e| e.file_name());
            let start = pending.len();
            for entry in entries {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if depth < 4 && kind.is_dir() {
                    pending.push((entry.path(), depth + 1));
                } else if kind.is_file() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if wanted.contains(name.as_str()) {
                        files.entry(name).or_insert_with(|| entry.path());
                    }
                }
            }
            pending[start..].reverse();
        }
    }
    files
}

fn folders() -> Vec<PathBuf> {
    let under = |variable: &str, folder: &str| {
        let root = env::var_os(variable).filter(|root| !root.is_empty());
        root.map(|root| PathBuf::from(root).join(folder))
    };
    let folders = if cfg!(windows) {
        vec![
            under("WINDIR", "Fonts"),
            under("LOCALAPPDATA", "Microsoft/Windows/Fonts"),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            Some("/System/Library/Fonts".into()),
            Some("/System/Library/Fonts/Supplemental".into()),
            Some("/Library/Fonts".into()),
            under("HOME", "Library/Fonts"),
        ]
    } else {
        vec![
            under("HOME", ".fonts"),
            under("HOME", ".local/share/fonts"),
            Some("/usr/local/share/fonts".into()),
            Some("/usr/share/fonts".into()),
        ]
    };
    folders.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_survive_truncation_and_respect_the_remaining_budget() {
        let path = env::temp_dir().join(format!("font-data-{}", std::process::id()));
        std::fs::write(&path, b"test").unwrap();
        assert!(read_font(path.clone(), 3).is_none());
        let bytes = read_font(path.clone(), 4).unwrap();
        std::fs::write(&path, []).unwrap();
        assert_eq!(&*bytes, b"test");
        assert!(read_font(path.clone(), 4).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ordered_roots_and_entries_decide_which_file_is_used() {
        let root = env::temp_dir().join(format!("font-folders-{}", std::process::id()));
        let roots = ["full", "first", "last"].map(|name| root.join(name));
        for folder in &roots {
            std::fs::create_dir_all(folder).unwrap();
        }
        for name in ["c", "b", "a"] {
            std::fs::write(roots[0].join(name), []).unwrap();
        }
        for folder in &roots[1..] {
            for name in ["arial.ttf", "Arial.ttf"] {
                std::fs::write(folder.join(name), []).unwrap();
            }
        }
        assert_eq!(
            discover(roots.to_vec(), 2)["arial.ttf"],
            roots[1].join("Arial.ttf")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn query(name: &[u8], character: char, collection: Option<CjkCollection>) -> SystemFontQuery {
        SystemFontQuery {
            character,
            selector: None,
            vertical: false,
            collection,
            name: name.to_vec(),
            serif: false,
            bold: false,
            italic: false,
            fixed_pitch: false,
        }
    }

    fn ranked(query: &SystemFontQuery) -> Vec<&'static Family> {
        let key = style_key(query);
        super::ranked(query, &key.0, key.4)
    }

    fn first(query: &SystemFontQuery) -> (Script, bool, &'static str) {
        let family = ranked(query)[0];
        (family.script, family.serif, family.faces[0].0)
    }

    #[test]
    fn the_name_the_language_and_the_style_choose_the_font() {
        let japan = Some(CjkCollection::Japanese);
        let china = Some(CjkCollection::SimplifiedChinese);
        for (name, character, collection, expected) in [
            (&b"ABCDEF+MS-Mincho"[..], '日', japan, "msmincho.ttc"),
            (b"MS-PGothic,Bold", '日', japan, "msgothic.ttc"),
            // The name in Shift-JIS and in GBK.
            (b"\x82l\x82r\x96\xBE\x92\xA9", '日', japan, "msmincho.ttc"),
            (b"\xCB\xCE\xCC\xE5", '中', china, "simsun.ttc"),
            (b"HeiseiMin-W3", '日', japan, "msmincho.ttc"),
            (b"HeiseiKakuGo-W5", '日', japan, "msgothic.ttc"),
            (b"Unknown", '中', china, "simhei.ttf"),
            (b"Unknown", '한', None, "malgun.ttf"),
            (b"Unknown", 'カ', None, "msgothic.ttc"),
            (b"Meiryo-Bold", '日', None, "meiryo.ttc"),
            (b"TimesNewRomanPS-BoldMT", 'Б', None, "times.ttf"),
            (b"Unknown-Serif", 'Б', None, "times.ttf"),
            (b"Unknown", 'Б', None, "arial.ttf"),
            (b"Wingdings-Regular", '\u{1F5F9}', None, "arialuni.ttf"),
            (b"Wingdings-Regular", '\u{2751}', None, "arial.ttf"),
            (b"CourierNew", 'Б', None, "cour.ttf"),
        ] {
            let query = query(name, character, collection);
            assert_eq!(first(&query).2, expected, "{}", name.escape_ascii());
        }
        let mut korean = query(b"Unknown", '한', Some(CjkCollection::Korean));
        korean.serif = true;
        assert_eq!(first(&korean), (Korean, true, "batang.ttc"));
    }

    #[test]
    fn collection_then_regional_name_choose_the_face_inside_a_shared_file() {
        let tc = Some(CjkCollection::TraditionalChinese);
        let sc = Some(CjkCollection::SimplifiedChinese);
        let songti = "songti.ttc";
        let sans = "notosanscjk-regular.ttc";
        let serif = "notoserifcjk-regular.ttc";
        let traditional = "STSongti-TC-Regular";
        let simplified = "STSongti-SC-Regular";
        for (name, collection, file, face) in [
            (traditional, tc, songti, traditional),
            (traditional, None, songti, traditional),
            (simplified, tc, songti, traditional),
            (traditional, sc, songti, simplified),
            ("SourceHanSansSC-Regular", sc, sans, "NotoSansCJKsc"),
            ("SourceHanSansSC-Regular", None, sans, "NotoSansCJKsc"),
            ("SourceHanSansJP-Regular", sc, sans, "NotoSansCJKsc"),
            ("SourceHanSansSC-Regular", tc, sans, "NotoSansCJKtc"),
            ("SourceHanSerifTC-Regular", None, serif, "NotoSerifCJKtc"),
            ("SourceHanSansHC-Regular", None, sans, "NotoSansCJKhk"),
            ("SourceHanSansK-Regular", None, sans, "NotoSansCJKkr"),
            ("SourceHanSans-Regular", None, sans, "NotoSansCJKjp"),
            ("STHeitiTC-Light", None, "stheiti light.ttc", "STHeitiTC"),
        ] {
            let first = ranked(&query(name.as_bytes(), '日', collection))[0];
            assert_eq!(first.faces[0], (file, face, 0), "{name} {collection:?}");
        }
        // Even a family with no local namesake loses to the collection.
        let first = ranked(&query(b"MS-Mincho", '日', tc))[0];
        assert_eq!((first.script, first.serif), (TraditionalChinese, true));
    }

    #[test]
    fn the_name_overrides_the_flags() {
        let china = Some(CjkCollection::SimplifiedChinese);
        // SimHei by its Chinese name, with the serif flag set.
        let mut hei = query(b"\xBA\xDA\xCC\xE5,Bold", '中', china);
        hei.serif = true;
        assert!(!first(&hei).1);
        // SimSun without the flag: the next font has serifs too.
        let next = ranked(&query(b"SimSun", '中', china))[1];
        assert!(next.serif && next.script == SimplifiedChinese);
    }

    #[test]
    fn every_script_is_tried_once() {
        for character in ['日', 'カ', '한', 'Б', '\u{3105}'] {
            for collection in [
                None,
                Some(CjkCollection::Japanese),
                Some(CjkCollection::SimplifiedChinese),
                Some(CjkCollection::TraditionalChinese),
                Some(CjkCollection::Korean),
            ] {
                let scripts = scripts(&query(b"", character, collection), "", None);
                for script in FAMILIES.iter().map(|family| family.script) {
                    let count = scripts.iter().filter(|other| **other == script).count();
                    assert_eq!(count, 1, "{script:?} in {scripts:?}");
                }
            }
        }
    }
}
