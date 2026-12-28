//! Installed fonts for PDF text whose font the file does not carry.
//!
//! This is the one owner of that choice. The process installs it once, so the
//! screen, print, picture export, OCR and Scan Cleanup draw the same shapes.
//! A font is looked for by file name and only when a drawn character needs it.
//! No font is opened to find out what it is.

use evb_pdf_tile::{set_system_fonts, CjkCollection, SystemFont, SystemFontQuery};
use memmap2::Mmap;
use std::{
    cmp::Reverse,
    collections::HashMap,
    env,
    fs::File,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};
use Script::{Alphabetic, Any, Japanese, Korean, SimplifiedChinese, TraditionalChinese};

/// Lends the installed fonts to every page that this process draws.
pub fn install() {
    set_system_fonts(Arc::new(find));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

const fn family(
    script: Script,
    serif: bool,
    names: &'static [&'static str],
    faces: &'static [Face],
) -> Family {
    Family {
        script,
        serif,
        mono: false,
        names,
        faces,
    }
}

// The suffixes for regular, bold, italic and bold italic differ between
// packages. Some Windows families also ship under a longer name on macOS.
macro_rules! latin {
    ($style:ident, $names:expr => $base:literal, $reg:literal, $bold:literal, $italic:literal, $both:literal $(, $mac:literal)?) => {
        Family {
            mono: matches!(LatinStyle::$style, LatinStyle::Mono),
            ..family(Alphabetic, matches!(LatinStyle::$style, LatinStyle::Serif), $names, &[
                (concat!($base, $reg, ".ttf"), "", 0),
                (concat!($base, $bold, ".ttf"), "", BOLD),
                (concat!($base, $italic, ".ttf"), "", ITALIC),
                (concat!($base, $both, ".ttf"), "", BOLD | ITALIC),
                $((concat!($mac, ".ttf"), "", 0),
                  (concat!($mac, " bold.ttf"), "", BOLD),
                  (concat!($mac, " italic.ttf"), "", ITALIC),
                  (concat!($mac, " bold italic.ttf"), "", BOLD | ITALIC),)?
            ])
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
        family($script, $serif, $names, &[
            $(($regular, "", 0),)+
            $($(($bold, "", BOLD),)+)?
        ])
    };
}

// Noto packages the same regional faces as individual files, collections
// and variable collections. Source Han uses K and HC for Korean and Hong Kong.
macro_rules! noto_cjk {
    ($script:ident, $serif:literal, $style:literal, $title:literal, $region:literal, $han:literal) => {
        family(
            $script,
            $serif,
            &[
                concat!("noto", $style, "cjk", $region),
                concat!("noto", $style, $region),
                concat!("sourcehan", $style, $han),
                concat!("sourcehan", $style, $region),
                concat!("sourcehan", $style),
            ],
            &[
                (
                    concat!("noto", $style, "cjk-regular.ttc"),
                    concat!("Noto", $title, "CJK", $region),
                    0,
                ),
                (
                    concat!("noto", $style, "cjk-bold.ttc"),
                    concat!("Noto", $title, "CJK", $region),
                    BOLD,
                ),
                (
                    concat!("noto", $style, "cjk", $region, "-regular.otf"),
                    "",
                    0,
                ),
                (
                    concat!("noto", $style, "cjk", $region, "-bold.otf"),
                    "",
                    BOLD,
                ),
                (
                    concat!("noto", $style, "cjk-vf.ttc"),
                    concat!("Noto", $title, "CJK", $region),
                    0,
                ),
            ],
        )
    };
}

/// In the order of preference within one script and style.
const FAMILIES: &[Family] = &[
    latin!(Serif, &["timesnewroman", "times"] => "times", "", "bd", "i", "bi", "times new roman"),
    latin!(Serif, &["liberationserif"] =>
        "liberationserif", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["georgia"] => "georgia", "", "b", "i", "z", "georgia"),
    family(
        Alphabetic,
        true,
        &["cambria"],
        &[
            ("cambria.ttc", "Cambria", 0),
            ("cambriab.ttf", "", BOLD),
            ("cambriai.ttf", "", ITALIC),
            ("cambriaz.ttf", "", BOLD | ITALIC),
        ],
    ),
    latin!(Serif, &["notoserif"] => "notoserif", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["dejavuserif"] => "dejavuserif", "", "-bold", "-italic", "-bolditalic"),
    latin!(Serif, &["freeserif"] => "freeserif", "", "bold", "italic", "bolditalic"),
    latin!(Sans, &["arial", "helvetica"] => "arial", "", "bd", "i", "bi", "arial"),
    latin!(Sans, &["liberationsans"] =>
        "liberationsans", "-regular", "-bold", "-italic", "-bolditalic"),
    latin!(Sans, &["calibri"] => "calibri", "", "b", "i", "z"),
    latin!(Sans, &["verdana"] => "verdana", "", "b", "i", "z", "verdana"),
    family(
        Alphabetic,
        false,
        &["tahoma"],
        &[
            ("tahoma.ttf", "", 0),
            ("tahomabd.ttf", "", BOLD),
            ("tahoma bold.ttf", "", BOLD),
        ],
    ),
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
    family(
        Japanese,
        true,
        &["hiramin", "hiraginomin"],
        &[
            ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W3", 0),
            ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W6", BOLD),
        ],
    ),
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
    family(
        SimplifiedChinese,
        true,
        &["stsongti", "songti", "stsongtisc", "songtisc"],
        &[
            ("songti.ttc", "STSongti-SC-Regular", 0),
            ("songti.ttc", "STSongti-SC-Bold", BOLD),
        ],
    ),
    noto_cjk!(SimplifiedChinese, true, "serif", "Serif", "sc", "sc"),
    files!(SimplifiedChinese, true, &["umingcn", "arplumingcn"] => ["uming.ttc"]),
    files!(SimplifiedChinese, false, &["simhei"] => ["simhei.ttf"]),
    family(
        SimplifiedChinese,
        false,
        &["stheiti", "stheitisc", "heitisc"],
        &[
            ("stheiti light.ttc", "STHeitiSC", 0),
            ("stheiti medium.ttc", "STHeitiSC", BOLD),
        ],
    ),
    files!(SimplifiedChinese, false, &["microsoftyahei", "msyh"] =>
        ["msyh.ttc"] bold ["msyhbd.ttc"]),
    family(
        SimplifiedChinese,
        false,
        &["hiraginosansgb"],
        &[
            ("hiragino sans gb.ttc", "HiraginoSansGB-W3", 0),
            ("hiragino sans gb.ttc", "HiraginoSansGB-W6", BOLD),
        ],
    ),
    noto_cjk!(SimplifiedChinese, false, "sans", "Sans", "sc", "sc"),
    files!(SimplifiedChinese, false, &["wenquanyi"] => ["wqy-microhei.ttc", "wqy-zenhei.ttc"]),
    files!(TraditionalChinese, true, &["mingliu", "pmingliu", "lisong", "msung"] =>
        ["mingliu.ttc"]),
    family(
        TraditionalChinese,
        true,
        &["stsongti", "songti", "stsongtitc", "songtitc"],
        &[
            ("songti.ttc", "STSongti-TC-Regular", 0),
            ("songti.ttc", "STSongti-TC-Bold", BOLD),
        ],
    ),
    noto_cjk!(TraditionalChinese, true, "serif", "Serif", "tc", "tc"),
    noto_cjk!(TraditionalChinese, true, "serif", "Serif", "hk", "hc"),
    files!(TraditionalChinese, false, &["microsoftjhenghei", "msjh", "mhei"] =>
        ["msjh.ttc"] bold ["msjhbd.ttc"]),
    family(
        TraditionalChinese,
        false,
        &["stheiti", "stheititc", "heititc"],
        &[
            ("stheiti light.ttc", "STHeitiTC", 0),
            ("stheiti medium.ttc", "STHeitiTC", BOLD),
        ],
    ),
    noto_cjk!(TraditionalChinese, false, "sans", "Sans", "tc", "tc"),
    noto_cjk!(TraditionalChinese, false, "sans", "Sans", "hk", "hc"),
    files!(Korean, true, &["batang", "gungsuh", "applemyungjo", "hysmyeongjo", "nanummyeongjo"] =>
        ["batang.ttc", "applemyungjo.ttf", "nanummyeongjo.ttf"] bold ["nanummyeongjobold.ttf"]),
    noto_cjk!(Korean, true, "serif", "Serif", "kr", "k"),
    family(
        Korean,
        false,
        &[
            "malgungothic",
            "gulim",
            "dotum",
            "applesdgothic",
            "nanumgothic",
            "hygothic",
        ],
        &[
            ("malgun.ttf", "", 0),
            ("malgunbd.ttf", "", BOLD),
            ("gulim.ttc", "", 0),
            ("applesdgothicneo.ttc", "AppleSDGothicNeo-Regular", 0),
            ("applesdgothicneo.ttc", "AppleSDGothicNeo-Bold", BOLD),
            ("nanumgothic.ttf", "", 0),
            ("nanumgothicbold.ttf", "", BOLD),
        ],
    ),
    noto_cjk!(Korean, false, "sans", "Sans", "kr", "k"),
    family(
        Any,
        false,
        &["arialunicode"],
        &[("arialuni.ttf", "", 0), ("arial unicode.ttf", "", 0)],
    ),
    family(Any, false, &["segoeui"], &[("segoeui.ttf", "", 0)]),
    family(Any, false, &[], &[("seguisym.ttf", "", 0)]),
    family(Any, false, &[], &[("apple symbols.ttf", "", 0)]),
    family(Any, false, &[], &[("leelawui.ttf", "", 0)]),
    family(Any, false, &[], &[("thonburi.ttc", "", 0)]),
    family(Any, false, &[], &[("notosansthai-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("notosanshebrew-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("notosansarmenian-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("notosansgeorgian-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("notosanssymbols2-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("notosansmath-regular.ttf", "", 0)]),
    family(Any, false, &[], &[("simsunb.ttf", "", 0)]),
    family(Any, false, &[], &[("mingliub.ttc", "", 0)]),
    family(Any, false, &[], &[("droidsansfallbackfull.ttf", "", 0)]),
];

/// A run of glyphs in one Adobe collection has a single family order.
/// Retain only the last order per worker. Each character still needs coverage.
fn find(query: &SystemFontQuery) -> Option<SystemFont> {
    let covering = |family: &&Family| {
        let font = open(family, query)?;
        font.has(query.character).then_some(font)
    };
    if query.collection.is_none() {
        return ranked(query).iter().find_map(covering);
    }
    type Order = (SystemFontQuery, Vec<&'static Family>);
    thread_local! {
        static LAST: std::cell::RefCell<Option<Order>> = const { std::cell::RefCell::new(None) };
    }
    LAST.with_borrow_mut(|last| {
        if let Some((previous, order)) = last.as_ref() {
            if previous.name == query.name
                && previous.collection == query.collection
                && previous.fixed_pitch == query.fixed_pitch
                && previous.serif == query.serif
            {
                return order.iter().find_map(covering);
            }
        }
        let (_, order) = last.insert((query.clone(), ranked(query)));
        order.iter().find_map(covering)
    })
}

/// All families, best first. For the characters of one script the order depends
/// on the PDF font alone, so a word does not mix fonts that all have it.
fn ranked(query: &SystemFontQuery) -> Vec<&'static Family> {
    let name = String::from_utf8_lossy(&query.name);
    let name = name.split_once('+').map_or(&*name, |(_, name)| name);
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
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
    let scripts = scripts(query, &name, region);
    // The name tells the style better than the flags, which many files set wrong.
    let serif = named
        .map(|family| family.serif)
        .or_else(|| serif_by_words(&query.name, &name))
        .unwrap_or(query.serif);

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

/// Opened fonts by face and by whether a variable font was set to bold.
/// None: the face is not installed or cannot be used.
type Opened = HashMap<(Face, bool), Option<SystemFont>>;

/// The installed font of a family that is nearest to the style.
fn open(family: &Family, query: &SystemFontQuery) -> Option<SystemFont> {
    /// Each file is mapped once. The system reads and drops its pages as needed.
    static OPEN: Mutex<Option<Opened>> = Mutex::new(None);

    let style = (u8::from(query.bold) * BOLD) | (u8::from(query.italic) * ITALIC);
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    let open = open.get_or_insert_default();
    [style, style & BOLD, 0]
        .into_iter()
        .flat_map(|style| family.faces.iter().filter(move |face| face.2 == style))
        .find_map(|face| {
            let font = open.entry((*face, query.bold));
            font.or_insert_with(|| read(face, query.bold)).clone()
        })
}

fn read(&(file, name, _): &Face, bold: bool) -> Option<SystemFont> {
    let file = File::open(installed(file)?).ok()?;
    // SAFETY: the mapping is only read. The file belongs to the system or to a
    // font the user installed; an installer replaces such a file and does not
    // change it in place.
    let data = unsafe { Mmap::map(&file) }.ok()?;
    SystemFont::new(Arc::new(data), name, if bold { 700. } else { 400. })
}

/// Windows and macOS keep fonts directly in known folders, and their file
/// systems ignore the case and the composition of a name.
#[cfg(any(windows, target_os = "macos"))]
fn installed(file: &str) -> Option<PathBuf> {
    let mut paths = folders().into_iter().map(|folder| folder.join(file));
    paths.find(|path| path.is_file())
}

/// Linux systems sort fonts into folders of their own. Only names are read, once.
#[cfg(not(any(windows, target_os = "macos")))]
fn installed(file: &str) -> Option<PathBuf> {
    static FILES: std::sync::LazyLock<HashMap<String, PathBuf>> = std::sync::LazyLock::new(|| {
        const MAX_FILES: usize = 20_000;
        let wanted: std::collections::HashSet<&str> = FAMILIES
            .iter()
            .flat_map(|family| family.faces.iter().map(|face| face.0))
            .collect();
        let mut files = HashMap::new();
        let mut seen = 0;
        let mut folders: Vec<_> = folders().into_iter().map(|folder| (folder, 0)).collect();
        while let Some((folder, depth)) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                seen += 1;
                if seen > MAX_FILES {
                    return files;
                }
                if depth < 4 && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push((entry.path(), depth + 1));
                } else if let Some(name) = entry.file_name().to_str().map(str::to_lowercase) {
                    if wanted.contains(&*name) {
                        files.entry(name).or_insert_with(|| entry.path());
                    }
                }
            }
        }
        files
    });
    FILES.get(file).cloned()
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
            Some("/usr/share/fonts".into()),
            Some("/usr/local/share/fonts".into()),
            under("HOME", ".local/share/fonts"),
            under("HOME", ".fonts"),
        ]
    };
    folders.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(name: &[u8], character: char, collection: Option<CjkCollection>) -> SystemFontQuery {
        SystemFontQuery {
            character,
            collection,
            name: name.to_vec(),
            serif: false,
            bold: false,
            italic: false,
            fixed_pitch: false,
        }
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
