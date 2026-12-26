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

const fn mono(names: &'static [&'static str], faces: &'static [Face]) -> Family {
    Family {
        mono: true,
        ..family(Alphabetic, false, names, faces)
    }
}

/// In the order of preference within one script and style.
const FAMILIES: &[Family] = &[
    family(
        Alphabetic,
        true,
        &["timesnewroman", "times"],
        &[
            ("times.ttf", "", 0),
            ("timesbd.ttf", "", BOLD),
            ("timesi.ttf", "", ITALIC),
            ("timesbi.ttf", "", BOLD | ITALIC),
            ("times new roman.ttf", "", 0),
            ("times new roman bold.ttf", "", BOLD),
            ("times new roman italic.ttf", "", ITALIC),
            ("times new roman bold italic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        true,
        &["liberationserif"],
        &[
            ("liberationserif-regular.ttf", "", 0),
            ("liberationserif-bold.ttf", "", BOLD),
            ("liberationserif-italic.ttf", "", ITALIC),
            ("liberationserif-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        true,
        &["georgia"],
        &[
            ("georgia.ttf", "", 0),
            ("georgiab.ttf", "", BOLD),
            ("georgiai.ttf", "", ITALIC),
            ("georgiaz.ttf", "", BOLD | ITALIC),
            ("georgia bold.ttf", "", BOLD),
            ("georgia italic.ttf", "", ITALIC),
            ("georgia bold italic.ttf", "", BOLD | ITALIC),
        ],
    ),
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
    family(
        Alphabetic,
        true,
        &["notoserif"],
        &[
            ("notoserif-regular.ttf", "", 0),
            ("notoserif-bold.ttf", "", BOLD),
            ("notoserif-italic.ttf", "", ITALIC),
            ("notoserif-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        true,
        &["dejavuserif"],
        &[
            ("dejavuserif.ttf", "", 0),
            ("dejavuserif-bold.ttf", "", BOLD),
            ("dejavuserif-italic.ttf", "", ITALIC),
            ("dejavuserif-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        true,
        &["freeserif"],
        &[
            ("freeserif.ttf", "", 0),
            ("freeserifbold.ttf", "", BOLD),
            ("freeserifitalic.ttf", "", ITALIC),
            ("freeserifbolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["arial", "helvetica"],
        &[
            ("arial.ttf", "", 0),
            ("arialbd.ttf", "", BOLD),
            ("ariali.ttf", "", ITALIC),
            ("arialbi.ttf", "", BOLD | ITALIC),
            ("arial bold.ttf", "", BOLD),
            ("arial italic.ttf", "", ITALIC),
            ("arial bold italic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["liberationsans"],
        &[
            ("liberationsans-regular.ttf", "", 0),
            ("liberationsans-bold.ttf", "", BOLD),
            ("liberationsans-italic.ttf", "", ITALIC),
            ("liberationsans-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["calibri"],
        &[
            ("calibri.ttf", "", 0),
            ("calibrib.ttf", "", BOLD),
            ("calibrii.ttf", "", ITALIC),
            ("calibriz.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["verdana"],
        &[
            ("verdana.ttf", "", 0),
            ("verdanab.ttf", "", BOLD),
            ("verdanai.ttf", "", ITALIC),
            ("verdanaz.ttf", "", BOLD | ITALIC),
            ("verdana bold.ttf", "", BOLD),
            ("verdana italic.ttf", "", ITALIC),
            ("verdana bold italic.ttf", "", BOLD | ITALIC),
        ],
    ),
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
    family(
        Alphabetic,
        false,
        &["notosans"],
        &[
            ("notosans-regular.ttf", "", 0),
            ("notosans-bold.ttf", "", BOLD),
            ("notosans-italic.ttf", "", ITALIC),
            ("notosans-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["dejavusans"],
        &[
            ("dejavusans.ttf", "", 0),
            ("dejavusans-bold.ttf", "", BOLD),
            ("dejavusans-oblique.ttf", "", ITALIC),
            ("dejavusans-boldoblique.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Alphabetic,
        false,
        &["freesans"],
        &[
            ("freesans.ttf", "", 0),
            ("freesansbold.ttf", "", BOLD),
            ("freesansoblique.ttf", "", ITALIC),
            ("freesansboldoblique.ttf", "", BOLD | ITALIC),
        ],
    ),
    mono(
        &["couriernew", "courier"],
        &[
            ("cour.ttf", "", 0),
            ("courbd.ttf", "", BOLD),
            ("couri.ttf", "", ITALIC),
            ("courbi.ttf", "", BOLD | ITALIC),
            ("courier new.ttf", "", 0),
            ("courier new bold.ttf", "", BOLD),
            ("courier new italic.ttf", "", ITALIC),
            ("courier new bold italic.ttf", "", BOLD | ITALIC),
        ],
    ),
    mono(
        &["liberationmono"],
        &[
            ("liberationmono-regular.ttf", "", 0),
            ("liberationmono-bold.ttf", "", BOLD),
            ("liberationmono-italic.ttf", "", ITALIC),
            ("liberationmono-bolditalic.ttf", "", BOLD | ITALIC),
        ],
    ),
    mono(
        &["dejavusansmono"],
        &[
            ("dejavusansmono.ttf", "", 0),
            ("dejavusansmono-bold.ttf", "", BOLD),
            ("dejavusansmono-oblique.ttf", "", ITALIC),
            ("dejavusansmono-boldoblique.ttf", "", BOLD | ITALIC),
        ],
    ),
    mono(
        &["freemono"],
        &[
            ("freemono.ttf", "", 0),
            ("freemonobold.ttf", "", BOLD),
            ("freemonooblique.ttf", "", ITALIC),
            ("freemonoboldoblique.ttf", "", BOLD | ITALIC),
        ],
    ),
    family(
        Japanese,
        true,
        &["msmincho", "mspmincho", "heiseimin", "kozmin", "ryumin"],
        &[("msmincho.ttc", "", 0)],
    ),
    family(
        Japanese,
        true,
        &["yumin"],
        &[("yumin.ttf", "", 0), ("yumindb.ttf", "", BOLD)],
    ),
    family(
        Japanese,
        true,
        &["hiramin", "hiraginomin"],
        &[
            ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W3", 0),
            ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W6", BOLD),
        ],
    ),
    family(
        Japanese,
        true,
        &[
            "notoserifcjkjp",
            "notoserifjp",
            "sourcehanserif",
            "sourcehanserifjp",
        ],
        &[
            ("notoserifcjk-regular.ttc", "NotoSerifCJKjp", 0),
            ("notoserifcjk-bold.ttc", "NotoSerifCJKjp", BOLD),
            ("notoserifcjkjp-regular.otf", "", 0),
            ("notoserifcjkjp-bold.otf", "", BOLD),
            ("notoserifcjk-vf.ttc", "NotoSerifCJKjp", 0),
        ],
    ),
    family(
        Japanese,
        true,
        &["ipamincho", "ipaexmincho", "takaomincho"],
        &[
            ("ipaexm.ttf", "", 0),
            ("ipam.ttf", "", 0),
            ("takaomincho.ttf", "", 0),
            ("fonts-japanese-mincho.ttf", "", 0),
        ],
    ),
    family(
        Japanese,
        false,
        &[
            "msgothic",
            "mspgothic",
            "msuigothic",
            "heiseikaku",
            "kozgo",
            "gothicbbb",
        ],
        &[("msgothic.ttc", "", 0)],
    ),
    family(
        Japanese,
        false,
        &["yugothic", "yugo"],
        &[
            ("yugothr.ttc", "", 0),
            ("yugothm.ttc", "", 0),
            ("yugothb.ttc", "", BOLD),
        ],
    ),
    family(
        Japanese,
        false,
        &["meiryo"],
        &[("meiryo.ttc", "", 0), ("meiryob.ttc", "", BOLD)],
    ),
    family(
        Japanese,
        false,
        &["hirakaku", "hiraginosans", "hiraginokaku"],
        &[
            ("ヒラギノ角ゴシック w3.ttc", "", 0),
            ("ヒラギノ角ゴシック w6.ttc", "", BOLD),
        ],
    ),
    family(
        Japanese,
        false,
        &[
            "notosanscjkjp",
            "notosansjp",
            "sourcehansans",
            "sourcehansansjp",
        ],
        &[
            ("notosanscjk-regular.ttc", "NotoSansCJKjp", 0),
            ("notosanscjk-bold.ttc", "NotoSansCJKjp", BOLD),
            ("notosanscjkjp-regular.otf", "", 0),
            ("notosanscjkjp-bold.otf", "", BOLD),
            ("notosanscjk-vf.ttc", "NotoSansCJKjp", 0),
        ],
    ),
    family(
        Japanese,
        false,
        &["ipagothic", "ipaexgothic", "takaogothic", "vlgothic"],
        &[
            ("ipaexg.ttf", "", 0),
            ("ipag.ttf", "", 0),
            ("takaogothic.ttf", "", 0),
            ("vl-gothic-regular.ttf", "", 0),
            ("fonts-japanese-gothic.ttf", "", 0),
        ],
    ),
    family(
        SimplifiedChinese,
        true,
        &["simsun", "nsimsun", "stsong", "fangsong", "stfangsong"],
        &[("simsun.ttc", "", 0)],
    ),
    family(
        SimplifiedChinese,
        true,
        &["stsongti", "songti", "stsongtisc", "songtisc"],
        &[
            ("songti.ttc", "STSongti-SC-Regular", 0),
            ("songti.ttc", "STSongti-SC-Bold", BOLD),
        ],
    ),
    family(
        SimplifiedChinese,
        true,
        &[
            "notoserifcjksc",
            "notoserifsc",
            "sourcehanserif",
            "sourcehanserifsc",
        ],
        &[
            ("notoserifcjk-regular.ttc", "NotoSerifCJKsc", 0),
            ("notoserifcjk-bold.ttc", "NotoSerifCJKsc", BOLD),
            ("notoserifcjksc-regular.otf", "", 0),
            ("notoserifcjksc-bold.otf", "", BOLD),
            ("notoserifcjk-vf.ttc", "NotoSerifCJKsc", 0),
        ],
    ),
    family(
        SimplifiedChinese,
        true,
        &["umingcn", "arplumingcn"],
        &[("uming.ttc", "", 0)],
    ),
    family(
        SimplifiedChinese,
        false,
        &["simhei"],
        &[("simhei.ttf", "", 0)],
    ),
    family(
        SimplifiedChinese,
        false,
        &["stheiti", "stheitisc", "heitisc"],
        &[
            ("stheiti light.ttc", "STHeitiSC", 0),
            ("stheiti medium.ttc", "STHeitiSC", BOLD),
        ],
    ),
    family(
        SimplifiedChinese,
        false,
        &["microsoftyahei", "msyh"],
        &[("msyh.ttc", "", 0), ("msyhbd.ttc", "", BOLD)],
    ),
    family(
        SimplifiedChinese,
        false,
        &["hiraginosansgb"],
        &[
            ("hiragino sans gb.ttc", "HiraginoSansGB-W3", 0),
            ("hiragino sans gb.ttc", "HiraginoSansGB-W6", BOLD),
        ],
    ),
    family(
        SimplifiedChinese,
        false,
        &[
            "notosanscjksc",
            "notosanssc",
            "sourcehansans",
            "sourcehansanssc",
        ],
        &[
            ("notosanscjk-regular.ttc", "NotoSansCJKsc", 0),
            ("notosanscjk-bold.ttc", "NotoSansCJKsc", BOLD),
            ("notosanscjksc-regular.otf", "", 0),
            ("notosanscjksc-bold.otf", "", BOLD),
            ("notosanscjk-vf.ttc", "NotoSansCJKsc", 0),
        ],
    ),
    family(
        SimplifiedChinese,
        false,
        &["wenquanyi"],
        &[("wqy-microhei.ttc", "", 0), ("wqy-zenhei.ttc", "", 0)],
    ),
    family(
        TraditionalChinese,
        true,
        &["mingliu", "pmingliu", "lisong", "msung"],
        &[("mingliu.ttc", "", 0)],
    ),
    family(
        TraditionalChinese,
        true,
        &["stsongti", "songti", "stsongtitc", "songtitc"],
        &[
            ("songti.ttc", "STSongti-TC-Regular", 0),
            ("songti.ttc", "STSongti-TC-Bold", BOLD),
        ],
    ),
    family(
        TraditionalChinese,
        true,
        &[
            "notoserifcjktc",
            "notoseriftc",
            "sourcehanserif",
            "sourcehanseriftc",
        ],
        &[
            ("notoserifcjk-regular.ttc", "NotoSerifCJKtc", 0),
            ("notoserifcjk-bold.ttc", "NotoSerifCJKtc", BOLD),
            ("notoserifcjktc-regular.otf", "", 0),
            ("notoserifcjktc-bold.otf", "", BOLD),
            ("notoserifcjk-vf.ttc", "NotoSerifCJKtc", 0),
        ],
    ),
    family(
        TraditionalChinese,
        true,
        &[
            "sourcehanserifhc",
            "sourcehanserifhk",
            "notoserifcjkhk",
            "notoserifhk",
        ],
        &[
            ("notoserifcjk-regular.ttc", "NotoSerifCJKhk", 0),
            ("notoserifcjk-bold.ttc", "NotoSerifCJKhk", BOLD),
            ("notoserifcjkhk-regular.otf", "", 0),
            ("notoserifcjkhk-bold.otf", "", BOLD),
            ("notoserifcjk-vf.ttc", "NotoSerifCJKhk", 0),
        ],
    ),
    family(
        TraditionalChinese,
        false,
        &["microsoftjhenghei", "msjh", "mhei"],
        &[("msjh.ttc", "", 0), ("msjhbd.ttc", "", BOLD)],
    ),
    family(
        TraditionalChinese,
        false,
        &["stheiti", "stheititc", "heititc"],
        &[
            ("stheiti light.ttc", "STHeitiTC", 0),
            ("stheiti medium.ttc", "STHeitiTC", BOLD),
        ],
    ),
    family(
        TraditionalChinese,
        false,
        &[
            "notosanscjktc",
            "notosanstc",
            "sourcehansans",
            "sourcehansanstc",
        ],
        &[
            ("notosanscjk-regular.ttc", "NotoSansCJKtc", 0),
            ("notosanscjk-bold.ttc", "NotoSansCJKtc", BOLD),
            ("notosanscjktc-regular.otf", "", 0),
            ("notosanscjktc-bold.otf", "", BOLD),
            ("notosanscjk-vf.ttc", "NotoSansCJKtc", 0),
        ],
    ),
    family(
        TraditionalChinese,
        false,
        &[
            "sourcehansanshc",
            "sourcehansanshk",
            "notosanscjkhk",
            "notosanshk",
        ],
        &[
            ("notosanscjk-regular.ttc", "NotoSansCJKhk", 0),
            ("notosanscjk-bold.ttc", "NotoSansCJKhk", BOLD),
            ("notosanscjkhk-regular.otf", "", 0),
            ("notosanscjkhk-bold.otf", "", BOLD),
            ("notosanscjk-vf.ttc", "NotoSansCJKhk", 0),
        ],
    ),
    family(
        Korean,
        true,
        &[
            "batang",
            "gungsuh",
            "applemyungjo",
            "hysmyeongjo",
            "nanummyeongjo",
        ],
        &[
            ("batang.ttc", "", 0),
            ("applemyungjo.ttf", "", 0),
            ("nanummyeongjo.ttf", "", 0),
            ("nanummyeongjobold.ttf", "", BOLD),
        ],
    ),
    family(
        Korean,
        true,
        &[
            "notoserifcjkkr",
            "notoserifkr",
            "sourcehanserif",
            "sourcehanserifk",
        ],
        &[
            ("notoserifcjk-regular.ttc", "NotoSerifCJKkr", 0),
            ("notoserifcjk-bold.ttc", "NotoSerifCJKkr", BOLD),
            ("notoserifcjkkr-regular.otf", "", 0),
            ("notoserifcjkkr-bold.otf", "", BOLD),
            ("notoserifcjk-vf.ttc", "NotoSerifCJKkr", 0),
        ],
    ),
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
    family(
        Korean,
        false,
        &[
            "notosanscjkkr",
            "notosanskr",
            "sourcehansans",
            "sourcehansansk",
        ],
        &[
            ("notosanscjk-regular.ttc", "NotoSansCJKkr", 0),
            ("notosanscjk-bold.ttc", "NotoSansCJKkr", BOLD),
            ("notosanscjkkr-regular.otf", "", 0),
            ("notosanscjkkr-bold.otf", "", BOLD),
            ("notosanscjk-vf.ttc", "NotoSansCJKkr", 0),
        ],
    ),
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

/// The first font in the order of `ranked` that has the character.
fn find(query: &SystemFontQuery) -> Option<SystemFont> {
    ranked(query).into_iter().find_map(|family| {
        let font = open(family, query)?;
        font.has(query.character).then_some(font)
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
    let mut scripts = [
        first,
        SimplifiedChinese,
        Japanese,
        TraditionalChinese,
        Korean,
        Any,
    ];
    if first == Alphabetic {
        scripts = [
            first,
            Any,
            SimplifiedChinese,
            Japanese,
            TraditionalChinese,
            Korean,
        ];
    } else if let Some(double) = (1..5).find(|index| scripts[*index] == first) {
        scripts[double] = Alphabetic;
        scripts[double..5].rotate_left(1);
    }
    scripts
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
