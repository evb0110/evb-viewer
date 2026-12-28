//! Installed fonts for PDF text whose font the file does not carry.
//!
//! The engine resolves missing forms lazily, outside the desktop process.
//! Only the filenames below can be opened.

use evb_pdf_tile::{
    set_system_fonts, CjkCollection, SystemFont, SystemFontMatch, SystemFontQuery, SystemGlyph,
};
use std::{
    cmp::Reverse,
    collections::HashMap,
    env,
    fs::File,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    sync::{mpsc, Arc, LazyLock, Mutex, PoisonError},
};
use CjkCollection::{Japanese, Korean, SimplifiedChinese, TraditionalChinese};
use Script::{Alphabetic, Any, Regional};

/// Lends the installed fonts to every page that this process draws.
pub fn install(notify: Arc<dyn Fn(u64) + Send + Sync>) {
    let cache = LazyLock::new(move || Mutex::new(Resolver::watch(folders(), notify)));
    set_system_fonts(Arc::new(move |query| {
        cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup(query)
    }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Script {
    Alphabetic,
    Regional(CjkCollection),
    /// Signs and rare characters. Asked last.
    Any,
}

const JP: Script = Regional(Japanese);
const SC: Script = Regional(SimplifiedChinese);
const TC: Script = Regional(TraditionalChinese);
const KR: Script = Regional(Korean);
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
    ($script:expr, $serif:literal, $names:expr => [$($regular:literal),+] $(bold [$($bold:literal),+])?) => {
        collection!($script, $serif, $names =>
            $(($regular, "", 0),)+
            $($(($bold, "", BOLD),)+)?
        )
    };
}

// The PostScript name selects a face inside a collection.
macro_rules! collection {
    ($script:expr, $serif:literal, $names:expr => $($face:expr),+ $(,)?) => {
        Family { script: $script, serif: $serif, mono: false, names: $names, faces: &[$($face),+] }
    };
}

// Noto packages the same regional faces as individual files, collections
// and variable collections. Source Han uses K and HC for Korean and Hong Kong.
macro_rules! noto_cjk {
    ($script:expr, $serif:literal, $style:literal, $title:literal, $region:literal, $han:literal) => {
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
    files!(JP, true, &["msmincho", "mspmincho", "heiseimin", "kozmin", "ryumin"] =>
        ["msmincho.ttc"]),
    files!(JP, true, &["yumin"] => ["yumin.ttf"] bold ["yumindb.ttf"]),
    collection!(JP, true, &["hiramin", "hiraginomin"] =>
        ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W3", 0), ("ヒラギノ明朝 pron.ttc", "HiraMinProN-W6", BOLD)),
    noto_cjk!(JP, true, "serif", "Serif", "jp", "jp"),
    files!(JP, true, &["ipamincho", "ipaexmincho", "takaomincho"] =>
        ["ipaexm.ttf", "ipam.ttf", "takaomincho.ttf", "fonts-japanese-mincho.ttf"]),
    files!(JP, false, &["msgothic", "mspgothic", "msuigothic", "heiseikaku", "kozgo", "gothicbbb"] =>
        ["msgothic.ttc"]),
    files!(JP, false, &["yugothic", "yugo"] =>
        ["yugothr.ttc", "yugothm.ttc"] bold ["yugothb.ttc"]),
    files!(JP, false, &["meiryo"] => ["meiryo.ttc"] bold ["meiryob.ttc"]),
    files!(JP, false, &["hirakaku", "hiraginosans", "hiraginokaku"] =>
        ["ヒラギノ角ゴシック w3.ttc"] bold ["ヒラギノ角ゴシック w6.ttc"]),
    noto_cjk!(JP, false, "sans", "Sans", "jp", "jp"),
    files!(JP, false, &["ipagothic", "ipaexgothic", "takaogothic", "vlgothic"] =>
        ["ipaexg.ttf", "ipag.ttf", "takaogothic.ttf", "vl-gothic-regular.ttf", "fonts-japanese-gothic.ttf"]),
    files!(SC, true, &["simsun", "nsimsun", "stsong", "fangsong", "stfangsong"] =>
        ["simsun.ttc"]),
    collection!(SC, true, &["stsongti", "songti", "stsongtisc", "songtisc"] =>
        ("songti.ttc", "STSongti-SC-Regular", 0), ("songti.ttc", "STSongti-SC-Bold", BOLD)),
    noto_cjk!(SC, true, "serif", "Serif", "sc", "sc"),
    files!(SC, true, &["umingcn", "arplumingcn"] => ["uming.ttc"]),
    files!(SC, false, &["simhei"] => ["simhei.ttf"]),
    collection!(SC, false, &["stheiti", "stheitisc", "heitisc"] =>
        ("stheiti light.ttc", "STHeitiSC", 0), ("stheiti medium.ttc", "STHeitiSC", BOLD)),
    files!(SC, false, &["microsoftyahei", "msyh"] =>
        ["msyh.ttc"] bold ["msyhbd.ttc"]),
    collection!(SC, false, &["hiraginosansgb"] =>
        ("hiragino sans gb.ttc", "HiraginoSansGB-W3", 0),
        ("hiragino sans gb.ttc", "HiraginoSansGB-W6", BOLD)),
    noto_cjk!(SC, false, "sans", "Sans", "sc", "sc"),
    files!(SC, false, &["wenquanyi"] => ["wqy-microhei.ttc", "wqy-zenhei.ttc"]),
    files!(TC, true, &["mingliu", "pmingliu", "lisong", "msung"] =>
        ["mingliu.ttc"]),
    collection!(TC, true, &["stsongti", "songti", "stsongtitc", "songtitc"] =>
        ("songti.ttc", "STSongti-TC-Regular", 0), ("songti.ttc", "STSongti-TC-Bold", BOLD)),
    noto_cjk!(TC, true, "serif", "Serif", "tc", "tc"),
    noto_cjk!(TC, true, "serif", "Serif", "hk", "hc"),
    files!(TC, false, &["microsoftjhenghei", "msjh", "mhei"] =>
        ["msjh.ttc"] bold ["msjhbd.ttc"]),
    collection!(TC, false, &["stheiti", "stheititc", "heititc"] =>
        ("stheiti light.ttc", "STHeitiTC", 0), ("stheiti medium.ttc", "STHeitiTC", BOLD)),
    noto_cjk!(TC, false, "sans", "Sans", "tc", "tc"),
    noto_cjk!(TC, false, "sans", "Sans", "hk", "hc"),
    files!(KR, true, &["batang", "gungsuh", "applemyungjo", "hysmyeongjo", "nanummyeongjo"] =>
        ["batang.ttc", "applemyungjo.ttf", "nanummyeongjo.ttf"] bold ["nanummyeongjobold.ttf"]),
    noto_cjk!(KR, true, "serif", "Serif", "kr", "k"),
    collection!(KR, false, &["malgungothic", "gulim", "dotum", "applesdgothic", "nanumgothic", "hygothic"] =>
        ("malgun.ttf", "", 0), ("malgunbd.ttf", "", BOLD), ("gulim.ttc", "", 0),
        ("applesdgothicneo.ttc", "AppleSDGothicNeo-Regular", 0),
        ("applesdgothicneo.ttc", "AppleSDGothicNeo-Bold", BOLD), ("nanumgothic.ttf", "", 0),
        ("nanumgothicbold.ttf", "", BOLD)),
    noto_cjk!(KR, false, "sans", "Sans", "kr", "k"),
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
type Paths = HashMap<String, Vec<PathBuf>>;
type Candidate = (Face, PathBuf, bool);
type Matches = (Arc<Vec<Candidate>>, HashMap<Form, Option<SystemGlyph>>);
const LIMIT: usize = 32 << 20;

struct Resolver {
    roots: Vec<Paths>,
    deadline: std::time::Instant,
    scanning: mpsc::Receiver<(usize, Paths)>,
    reads: mpsc::Sender<PathBuf>,
    results: mpsc::Receiver<Option<Vec<u8>>>,
    pending: Option<PathBuf>,
    arrivals: Arc<AtomicU64>,
    files: HashMap<PathBuf, Option<Arc<Vec<u8>>>>,
    faces: HashMap<(PathBuf, &'static str, bool), Option<SystemFont>>,
    orders: HashMap<Style, Matches>,
}

impl Resolver {
    #[cfg(test)]
    fn new(roots: Vec<PathBuf>) -> Self {
        Self::watch(roots, Arc::new(|_| {}))
    }

    fn watch(roots: Vec<PathBuf>, notify: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        let arrivals = Arc::new(AtomicU64::new(0));
        let (tx, scanning) = mpsc::channel();
        for (i, root) in roots.iter().cloned().enumerate() {
            let tx = tx.clone();
            let clock = arrivals.clone();
            let notify = notify.clone();
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = tx.send((i, discover(vec![root], 20_000)));
                drop(tx);
                notify(clock.fetch_add(1, Ordering::Release) + 1);
            });
        }
        let (reads, requests) = mpsc::channel();
        let (send, results) = mpsc::channel();
        let clock = arrivals.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            for path in requests {
                if send.send(read_font(path, LIMIT)).is_err() {
                    break;
                }
                notify(clock.fetch_add(1, Ordering::Release) + 1);
            }
        });
        Self {
            roots: vec![Paths::new(); roots.len()],
            deadline: std::time::Instant::now() + std::time::Duration::from_millis(100),
            scanning,
            reads,
            results,
            pending: None,
            arrivals,
            files: HashMap::new(),
            faces: HashMap::new(),
            orders: HashMap::new(),
        }
    }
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
    let named = FAMILIES
        .iter()
        .filter_map(|f| Some((Reverse(prefix(f, &name)?), f)))
        .min_by_key(|p| p.0)
        .map(|p| p.1);
    let region = query.collection.or_else(|| match named?.script {
        Regional(r) => Some(r),
        _ => None,
    });
    let script = scripts(query.character, &name, region)[0];
    let serif = serif_by_words(raw, &name).unwrap_or(query.serif);
    let serif = named.map_or(serif, |f| f.serif);
    (name, region, script, query.fixed_pitch, serif, style)
}

impl Resolver {
    fn lookup(&mut self, query: &SystemFontQuery) -> SystemFontMatch {
        use std::time::{Duration, Instant};
        // Snapshot before polling so a completion racing this lookup cannot be lost.
        let seen = self.arrivals.load(Ordering::Acquire);
        let incomplete = loop {
            let wait = self.deadline.saturating_duration_since(Instant::now());
            match self.scanning.recv_timeout(wait) {
                Ok((i, paths)) => {
                    self.roots[i] = paths;
                    self.orders.clear();
                }
                Err(reason) => break reason == mpsc::RecvTimeoutError::Timeout,
            }
        };
        if let (Some(path), Ok(data)) = (&self.pending, self.results.try_recv()) {
            self.files.insert(path.clone(), data.map(Arc::new));
            self.pending = None;
        }
        let key = style_key(query);
        let query = &SystemFontQuery {
            collection: key.1,
            ..query.clone()
        };
        if self.orders.len() >= 32 && !self.orders.contains_key(&key) {
            self.orders.clear();
        }
        let (candidates, forms) = self.orders.entry(key.clone()).or_insert_with(|| {
            let styles = [[0, 1, 2, 3], [1, 0, 3, 2], [2, 0, 3, 1], [3, 1, 0, 2]];
            let mut candidates = Vec::new();
            for family in ranked(query, &key.0, key.4) {
                let uncertain = query.collection.is_some() && family.script != key.2;
                for wanted in styles[usize::from(key.5)] {
                    for &face in family.faces.iter().filter(|f| f.2 == wanted) {
                        for root in &self.roots {
                            for path in root.get(face.0).into_iter().flatten() {
                                candidates.push((face, path.clone(), uncertain));
                            }
                        }
                    }
                }
            }
            (Arc::new(candidates), HashMap::new())
        });
        let form = (query.character, query.selector, query.vertical);
        if let Some(hit) = forms.get(&form) {
            return SystemFontMatch {
                glyph: hit.clone(),
                provisional: None,
            };
        }
        let mut found = None;
        let mut skipped = incomplete;
        for &(face, ref path, uncertain) in candidates.clone().iter() {
            if !self.files.contains_key(path) {
                if self.pending.is_some() {
                    skipped = true;
                    continue;
                }
                let used: usize = self.files.values().flatten().map(|b| b.len()).sum();
                if used > 2 * LIMIT {
                    self.files.clear();
                    self.faces.clear();
                    self.orders.clear();
                }
                if self.reads.send(path.clone()).is_err() {
                    return SystemFontMatch::default();
                }
                let Ok(data) = self.results.recv_timeout(Duration::from_millis(100)) else {
                    self.pending = Some(path.clone());
                    skipped = true;
                    continue;
                };
                self.files.insert(path.clone(), data.map(Arc::new));
            }
            let id = (path.clone(), face.1, query.bold);
            let weight = if query.bold { 700. } else { 400. };
            let font = self
                .faces
                .entry(id)
                .or_insert_with(|| SystemFont::new(self.files[path].clone()?, face.1, weight));
            if let Some(mut glyph) = font.as_ref().and_then(|f| f.resolve(query)) {
                glyph.uncertain = uncertain || skipped;
                found = Some(glyph);
                break;
            }
        }
        if skipped {
            return SystemFontMatch {
                glyph: found,
                provisional: Some((self.arrivals.clone(), seen)),
            };
        }
        if let Some((_, forms)) = self.orders.get_mut(&key) {
            if forms.len() >= 512 {
                forms.clear();
            }
            forms.insert(form, found.clone());
        }
        SystemFontMatch {
            glyph: found,
            provisional: None,
        }
    }
}

fn read_font(path: PathBuf, remaining: usize) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=remaining.min(32 << 20) as u64).contains(&meta.len()) {
        return None;
    }
    let mut bytes = vec![0; meta.len() as usize];
    #[cfg(unix)]
    {
        use rayon::prelude::*;
        use std::os::unix::fs::FileExt;
        static POOL: LazyLock<Option<rayon::ThreadPool>> =
            LazyLock::new(|| rayon::ThreadPoolBuilder::new().num_threads(4).build().ok());
        let chunk = bytes.len().div_ceil(4).max(4 << 20);
        POOL.as_ref()?
            .install(|| {
                bytes
                    .par_chunks_mut(chunk)
                    .enumerate()
                    .try_for_each(|(i, part)| file.read_exact_at(part, (i * chunk) as u64))
            })
            .ok()?;
    }
    #[cfg(not(unix))]
    std::io::Read::read_exact(&mut &file, &mut bytes).ok()?;
    let after = file.metadata().ok()?;
    (meta.len() == after.len() && meta.modified().ok()? == after.modified().ok()?).then_some(bytes)
}

fn prefix(family: &Family, name: &str) -> Option<usize> {
    family
        .names
        .iter()
        .filter(|start| name.starts_with(**start))
        .map(|s| s.len())
        .max()
}

fn ranked(query: &SystemFontQuery, name: &str, serif: bool) -> Vec<&'static Family> {
    let scripts = scripts(query.character, name, query.collection);
    let mut families: Vec<_> = FAMILIES.iter().collect();
    families.sort_by_cached_key(|family| {
        let script = scripts.iter().position(|script| *script == family.script);
        let mono = family.script == Alphabetic && family.mono != query.fixed_pitch;
        let other_region = query.collection.is_some() && family.script != scripts[0];
        (
            other_region,
            Reverse(prefix(family, name)),
            script,
            mono,
            family.serif != serif,
        )
    });
    families
}

/// The style that a word in the font name tells, in the encodings of Windows too.
fn serif_by_words(raw: &[u8], name: &str) -> Option<bool> {
    let written = |word: &[u8]| raw.windows(word.len()).any(|part| part == word);
    let named = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if written(b"\x83S\x83V\x83b\x83N")
        || written(b"\xBA\xDA")
        || named(&["gothic", "sans", "kaku", "yahei", "dotum"])
    {
        Some(false)
    } else if written(b"\x96\xBE\x92\xA9")
        || written(b"\xCB\xCE\xCC\xE5")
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
fn scripts(character: char, name: &str, region: Option<CjkCollection>) -> [Script; 6] {
    let first = region.map(Regional).unwrap_or_else(|| match character {
        '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF61}'..='\u{FF9F}' => JP,
        '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7FF}' => KR,
        '\u{3100}'..='\u{312F}' => TC,
        '\u{2E80}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FE30}'..='\u{FE4F}'
        | '\u{FF00}'..='\u{FFEF}'
        | '\u{20000}'..='\u{3FFFF}' => SC,
        '\u{10000}'.. if name.starts_with("wingdings") => Any,
        _ => Alphabetic,
    });
    let mut order = [SC, JP, TC, KR, Alphabetic, Any];
    if first == Alphabetic {
        order.rotate_right(2);
    } else if let Some(index) = order.iter().position(|script| *script == first) {
        order[..=index].rotate_right(1);
    }
    order
}

fn discover(roots: Vec<PathBuf>, limit: usize) -> Paths {
    let wanted: std::collections::HashSet<_> = FAMILIES
        .iter()
        .flat_map(|f| f.faces.iter().map(|face| face.0))
        .collect();
    let mut files = Paths::new();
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
                        files.entry(name).or_default().push(entry.path());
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
    #[cfg(windows)]
    let roots = [
        under("WINDIR", "Fonts"),
        under("LOCALAPPDATA", "Microsoft/Windows/Fonts"),
    ];
    #[cfg(target_os = "macos")]
    let roots = [
        Some("/System/Library/Fonts".into()),
        Some("/Library/Fonts".into()),
        under("HOME", "Library/Fonts"),
    ];
    #[cfg(not(any(windows, target_os = "macos")))]
    let roots = [
        Some("/usr/share/fonts".into()),
        Some("/usr/local/share/fonts".into()),
        under("HOME", ".local/share/fonts"),
        under("HOME", ".fonts"),
    ];
    roots.into_iter().flatten().collect()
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
            discover(roots.to_vec(), 2)["arial.ttf"][0],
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
        super::ranked(
            &SystemFontQuery {
                collection: key.1,
                ..query.clone()
            },
            &key.0,
            key.4,
        )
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
        assert_eq!(first(&korean), (KR, true, "batang.ttc"));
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
        assert_eq!((first.script, first.serif), (TC, true));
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
        assert!(next.serif && next.script == SC);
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
                let scripts = scripts(character, "", collection);
                for script in FAMILIES.iter().map(|family| family.script) {
                    let count = scripts.iter().filter(|other| **other == script).count();
                    assert_eq!(count, 1, "{script:?} in {scripts:?}");
                }
            }
        }
    }
    #[test]
    fn identity_vertical_uses_the_named_region() {
        let mut vertical = query(b"SourceHanSansSC", '日', None);
        vertical.vertical = true;
        assert_eq!(
            style_key(&vertical).1,
            Some(CjkCollection::SimplifiedChinese)
        );
    }
    fn resolved(result: SystemFontMatch) -> SystemGlyph {
        result.glyph.expect("expected a resident glyph")
    }

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/boxes.ttf")
    }

    #[test]
    fn a_blocked_root_does_not_hide_fonts_and_completion_restores_certainty() {
        let mut resolver = Resolver::new(vec![]);
        resolver.roots.resize(2, Paths::new());
        let (tx, scanning) = mpsc::channel();
        resolver.scanning = scanning;
        let paths = Paths::from([("msmincho.ttc".into(), vec![fixture()])]);
        tx.send((0, paths)).unwrap();
        let q = query(b"MS-Mincho", '日', None);
        assert!(resolved(resolver.lookup(&q)).uncertain);
        tx.send((1, Paths::new())).unwrap();
        drop(tx);
        assert!(!resolved(resolver.lookup(&q)).uncertain);
        let mut vertical = query(b"SourceHanSansSC", '日', None);
        vertical.vertical = true;
        assert!(resolved(resolver.lookup(&vertical)).uncertain);
    }

    #[test]
    fn a_pending_read_keeps_resident_shapes_available() {
        let mut resolver = Resolver::new(vec![]);
        resolver.roots.push(Paths::from([
            ("arial.ttf".into(), vec![fixture()]),
            ("msmincho.ttc".into(), vec!["slow".into()]),
        ]));
        let local = query(b"Arial", 'Б', None);
        resolved(resolver.lookup(&local));
        let (tx, results) = mpsc::channel();
        resolver.results = results;
        let (reads, rx) = mpsc::channel();
        resolver.reads = reads;
        let slow = query(b"MS-Mincho", '日', None);
        assert!(resolved(resolver.lookup(&slow)).uncertain);
        assert!(resolver
            .lookup(&query(b"MS-Mincho", '本', None))
            .provisional
            .is_some());
        assert_eq!(rx.try_recv().unwrap(), PathBuf::from("slow"));
        resolved(resolver.lookup(&local));
        resolved(resolver.lookup(&query(b"Arial", '日', None)));
        assert!(rx.try_recv().is_err());
        tx.send(Some(std::fs::read(fixture()).unwrap())).unwrap();
        assert!(!resolved(resolver.lookup(&slow)).uncertain);
    }

    #[test]
    fn damaged_or_missing_installations_do_not_hide_a_second_copy() {
        let root = env::temp_dir().join(format!("font-copies-{}", std::process::id()));
        for name in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        std::fs::write(root.join("a/arial.ttf"), b"damaged").unwrap();
        std::fs::copy(fixture(), root.join("c/arial.ttf")).unwrap();
        let mut resolver = Resolver::new(vec![root.clone()]);
        resolved(resolver.lookup(&query(b"Arial", 'Б', None)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn four_large_fonts_work_in_every_visit_order() {
        let root = env::temp_dir().join(format!("font-orders-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let families = [
            ("Arial", "arial.ttf"),
            ("Verdana", "verdana.ttf"),
            ("Calibri", "calibri.ttf"),
            ("Georgia", "georgia.ttf"),
        ];
        for (_, file) in families {
            let path = root.join(file);
            std::fs::copy(fixture(), &path).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(25 << 20)
                .unwrap();
        }
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    if a == b || b == c || a == c {
                        continue;
                    }
                    let mut resolver = Resolver::new(vec![root.clone()]);
                    for i in [a, b, c, 6 - a - b - c] {
                        let (name, file) = families[i];
                        resolved(resolver.lookup(&query(name.as_bytes(), 'Б', None)));
                        assert!(
                            resolver
                                .files
                                .get(&root.join(file))
                                .is_some_and(Option::is_some),
                            "{file}"
                        );
                        assert!(
                            resolver
                                .files
                                .values()
                                .flatten()
                                .map(|v| v.len())
                                .sum::<usize>()
                                <= 96 << 20
                        );
                    }
                }
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
