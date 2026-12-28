//! Installed fonts for PDF text whose font the file does not carry.
//!
//! The engine resolves missing forms lazily, outside the desktop process.
//! Only the filenames below can be opened.

use evb_pdf_tile::{set_system_fonts, CjkCollection, SystemFont, SystemFontQuery, SystemGlyph};
use std::{
    cmp::Reverse,
    collections::HashMap,
    env,
    fs::{File, Metadata},
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    sync::{mpsc, Arc, Mutex, Weak},
    task::Poll,
    time::{Duration, Instant},
};
use CjkCollection::{Japanese, Korean, SimplifiedChinese, TraditionalChinese};
use Script::{Alphabetic, Any, Regional};

const WAIT: Duration = Duration::from_millis(100);

type Directory = (usize, Paths);
type Remaining = Option<mpsc::Receiver<Directory>>;
type Match = Poll<Option<SystemGlyph>>;
type Notify = Arc<dyn Fn() + Send + Sync>;

enum Work {
    Lookup(SystemFontQuery, Instant, mpsc::Sender<Match>, Arc<AtomicU8>),
    Complete(Option<Directory>),
    Wake,
}

/// One owner for the cache, with bounded independent file reads.
/// Expired requests never start another file read.
pub fn install(interactive: Arc<AtomicBool>, notify: impl Fn() + Send + 'static) {
    let lookup = watch(|| Resolver::new(folders()), interactive, notify);
    set_system_fonts(Arc::new(lookup));
}

fn watch(
    discover: impl FnOnce() -> (Resolver, Remaining) + Send + 'static,
    interactive: Arc<AtomicBool>,
    notify: impl Fn() + Send + 'static,
) -> impl Fn(&SystemFontQuery) -> Match + Send + Sync {
    let (send, requests) = mpsc::sync_channel(8);
    let notify = Mutex::new(notify);
    let notify: Notify = Arc::new(move || notify.lock().unwrap()());
    let missed = Arc::new(AtomicBool::new(false));
    let wake = missed.clone();
    let listed = Arc::new(AtomicBool::new(false));
    let ready = listed.clone();
    let late = send.clone();
    let _ = std::thread::Builder::new().spawn(move || {
        let (mut resolver, rest) = discover();
        if let Some(rest) = rest {
            let _ = std::thread::Builder::new().spawn(move || {
                for path in rest {
                    if late.send(Work::Complete(Some(path))).is_err() {
                        return;
                    }
                }
                let _ = late.send(Work::Complete(None));
            });
        } else {
            drop(late);
        }
        ready.store(true, Ordering::Release);
        notify();
        while let Ok(first) = requests.recv() {
            for request in std::iter::once(first).chain(requests.try_iter().take(7)) {
                match request {
                    Work::Complete(path) => {
                        if let Some((i, files)) = path {
                            resolver.roots[i] = files;
                            resolver.pending_roots -= 1;
                        } else if resolver.pending_roots == 0 {
                            continue;
                        } else {
                            resolver.pending_roots = 0;
                        }
                        resolver.orders.clear();
                        notify();
                    }
                    Work::Lookup(query, deadline, reply, state) => {
                        let (result, deferred) = resolver.lookup(&query, deadline, &notify);
                        let retry = deferred || result.is_ready();
                        let _ = reply.send(result);
                        if retry && state.fetch_or(2, Ordering::AcqRel) == 1 {
                            wake.store(true, Ordering::Release);
                        }
                    }
                    Work::Wake => {}
                }
            }
            if wake.swap(false, Ordering::AcqRel) {
                notify();
            }
        }
    });
    move |query| {
        if interactive.load(Ordering::Acquire) && !listed.load(Ordering::Acquire) {
            return Poll::Pending;
        }
        let deadline = Instant::now() + WAIT;
        let (reply, rx) = mpsc::channel();
        let state = Arc::new(AtomicU8::new(0));
        let retry = || {
            missed.store(true, Ordering::Release);
            // If the queue is full, an admitted request will observe the flag.
            let _ = send.try_send(Work::Wake);
            Poll::Pending
        };
        match send.try_send(Work::Lookup(query.clone(), deadline, reply, state.clone())) {
            Ok(()) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(result) => result,
                Err(_) if state.fetch_or(1, Ordering::AcqRel) == 2 => retry(),
                Err(_) => Poll::Pending,
            },
            Err(mpsc::TrySendError::Full(_)) => retry(),
            Err(mpsc::TrySendError::Disconnected(_)) => Poll::Ready(None),
        }
    }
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
type Candidate = (Face, PathBuf, bool, usize);
type Matches = (Arc<Vec<Candidate>>, HashMap<Form, Option<SystemGlyph>>);
const LIMIT: usize = 32 << 20;
const LIVE_LIMIT: usize = 3 * LIMIT;

// The completion and a deferred consumer rendezvous exactly once.
fn signal(read: &AtomicU8, bit: u8, notify: &Notify) {
    if read.fetch_or(bit, Ordering::AcqRel) == 3 - bit {
        notify();
    }
}

enum Load {
    Open(Option<(File, Metadata)>),
    Done(Option<Vec<u8>>),
}

type Read = (mpsc::Receiver<Load>, Arc<AtomicU8>, usize, usize);

fn reading(
    root: usize,
    bytes: usize,
    notify: &Notify,
    work: impl FnOnce() -> Load + Send + 'static,
) -> Read {
    let (tx, rx) = mpsc::channel();
    let state = Arc::new(AtomicU8::new(0));
    let complete = state.clone();
    let notify = notify.clone();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(work());
        signal(&complete, 2, &notify);
    });
    (rx, state, root, bytes)
}

#[derive(Default)]
struct Resolver {
    roots: Vec<Paths>,
    pending_roots: usize,
    reads: HashMap<PathBuf, Read>,
    live: HashMap<PathBuf, (Weak<Vec<u8>>, usize)>,
    files: HashMap<PathBuf, Option<Arc<Vec<u8>>>>,
    faces: HashMap<(PathBuf, &'static str, bool), Option<SystemFont>>,
    orders: HashMap<Style, Matches>,
}

impl Resolver {
    fn new(roots: Vec<PathBuf>) -> (Self, Remaining) {
        let (tx, rx) = mpsc::channel();
        let count = roots.len();
        for (i, root) in roots.into_iter().enumerate() {
            let tx = tx.clone();
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = tx.send((i, discover(vec![root], 20_000)));
            });
        }
        drop(tx);
        Self::snapshot(count, rx)
    }

    fn snapshot(count: usize, rx: mpsc::Receiver<Directory>) -> (Self, Remaining) {
        let mut roots = vec![Paths::new(); count];
        let mut pending_roots = count;
        let deadline = Instant::now() + WAIT;
        let rest = loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((i, paths)) => {
                    roots[i] = paths;
                    pending_roots -= 1;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break Some(rx),
                Err(_) => break None,
            }
        };
        (
            Self {
                roots,
                pending_roots: if rest.is_some() { pending_roots } else { 0 },
                ..Self::default()
            },
            rest,
        )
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
    fn used(&mut self) -> usize {
        self.live.retain(|_, (data, _)| data.strong_count() != 0);
        self.live.values().map(|(_, bytes)| bytes).sum::<usize>()
            + self.reads.values().map(|read| read.3).sum::<usize>()
    }

    fn loaded(&mut self, path: PathBuf, result: Load, notify: &Notify) -> bool {
        let (_, state, root, _) = self.reads.remove(&path).expect("active read");
        let data = match result {
            Load::Open(Some((file, meta))) => {
                let bytes = meta.len() as usize;
                if self.used() + bytes > LIVE_LIMIT {
                    self.files.clear();
                    self.faces.clear();
                    self.orders.clear();
                }
                if self.used() + bytes > LIVE_LIMIT {
                    return false;
                }
                let read = reading(root, bytes, notify, move || {
                    Load::Done(read_font(file, meta))
                });
                if state.load(Ordering::Acquire) & 1 != 0 {
                    signal(&read.1, 1, notify);
                }
                self.reads.insert(path, read);
                return true;
            }
            Load::Open(None) => None,
            Load::Done(data) => data,
        }
        .map(Arc::new);
        if let Some(data) = &data {
            self.live
                .insert(path.clone(), (Arc::downgrade(data), data.len()));
        }
        self.files.insert(path, data);
        true
    }

    fn lookup(
        &mut self,
        query: &SystemFontQuery,
        deadline: Instant,
        notify: &Notify,
    ) -> (Match, bool) {
        let completed: Vec<_> = self
            .reads
            .iter()
            .filter_map(|(path, (read, ..))| match read.try_recv() {
                Ok(data) => Some((path.clone(), data)),
                Err(mpsc::TryRecvError::Disconnected) => Some((path.clone(), Load::Done(None))),
                Err(_) => None,
            })
            .collect();
        let mut declined = Vec::new();
        for (path, data) in completed {
            if !self.loaded(path.clone(), data, notify) {
                declined.push(path);
            }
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
                        for (index, root) in self.roots.iter().enumerate() {
                            for path in root.get(face.0).into_iter().flatten() {
                                candidates.push((face, path.clone(), uncertain, index));
                            }
                        }
                    }
                }
            }
            (Arc::new(candidates), HashMap::new())
        });
        let form = (query.character, query.selector, query.vertical);
        if let Some(hit) = forms.get(&form) {
            let mut hit = hit.clone();
            if let Some(glyph) = &mut hit {
                glyph.pending = self.pending_roots != 0;
            }
            let hit = if self.pending_roots != 0 && hit.is_none() {
                Poll::Pending
            } else {
                Poll::Ready(hit)
            };
            return (hit, false);
        }
        let mut pending = false;
        let mut deferred = false;
        let mut cacheable = true;
        let mut found = None;
        for &(face, ref path, uncertain, root) in candidates.clone().iter() {
            if !self.files.contains_key(path) {
                if let Some(data) = self.live.get(path).and_then(|(data, _)| data.upgrade()) {
                    self.files.insert(path.clone(), Some(data));
                }
            }
            if !self.files.contains_key(path) {
                let new = !self.reads.contains_key(path);
                if new {
                    if Instant::now() >= deadline {
                        pending = true;
                        deferred = true;
                        continue;
                    }
                    if declined.contains(path) {
                        cacheable = false;
                        continue;
                    }
                    // One blocked folder must not occupy another root's open slots.
                    if self.reads.iter().any(|(p, _)| p.parent() == path.parent())
                        || self.reads.values().filter(|r| r.2 == root).count() >= 4
                    {
                        for (_, state, ..) in self.reads.values() {
                            signal(state, 1, notify);
                        }
                        pending = true;
                        continue;
                    }
                    let file = path.clone();
                    self.reads.insert(
                        path.clone(),
                        reading(root, 0, notify, move || Load::Open(open_font(file, LIMIT))),
                    );
                }
                while let Some((read, state, ..)) = self.reads.get(path) {
                    let wait = if new {
                        deadline.saturating_duration_since(Instant::now())
                    } else {
                        Duration::ZERO
                    };
                    let data = match read.recv_timeout(wait) {
                        Ok(data) => data,
                        Err(mpsc::RecvTimeoutError::Disconnected) => Load::Done(None),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            signal(state, 1, notify);
                            pending = true;
                            break;
                        }
                    };
                    if !self.loaded(path.clone(), data, notify) {
                        declined.push(path.clone());
                        cacheable = false;
                        pending |= self.reads.values().any(|read| read.3 != 0);
                        break;
                    }
                }
                if !self.files.contains_key(path) {
                    continue;
                }
            }
            let id = (path.clone(), face.1, query.bold);
            let weight = if query.bold { 700. } else { 400. };
            let font = self
                .faces
                .entry(id)
                .or_insert_with(|| SystemFont::new(self.files[path].clone()?, face.1, weight));
            if let Some(mut glyph) = font.as_ref().and_then(|f| f.resolve(query)) {
                glyph.uncertain = uncertain;
                glyph.pending = pending || self.pending_roots != 0;
                found = Some(glyph);
                break;
            }
        }
        let kept = self.orders.get_mut(&key).filter(|_| cacheable && !pending);
        if let Some((_, forms)) = kept {
            if forms.len() >= 512 {
                forms.clear();
            }
            forms.insert(form, found.clone());
        }
        let result = if (pending || self.pending_roots != 0) && found.is_none() {
            Poll::Pending
        } else {
            Poll::Ready(found)
        };
        (result, deferred)
    }
}

fn open_font(path: PathBuf, remaining: usize) -> Option<(File, Metadata)> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=remaining.min(32 << 20) as u64).contains(&meta.len()) {
        return None;
    }
    Some((file, meta))
}

fn read_font(file: File, meta: Metadata) -> Option<Vec<u8>> {
    let mut bytes = vec![0; meta.len() as usize];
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
        assert!(open_font(path.clone(), 3).is_none());
        let (file, meta) = open_font(path.clone(), 4).unwrap();
        let bytes = read_font(file, meta).unwrap();
        std::fs::write(&path, []).unwrap();
        assert_eq!(&*bytes, b"test");
        assert!(open_font(path.clone(), 4).is_none());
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
    fn resolved(result: (Match, bool)) -> SystemGlyph {
        match result.0 {
            Poll::Ready(Some(glyph)) => glyph,
            _ => panic!("expected a resident glyph"),
        }
    }

    fn silent() -> Notify {
        Arc::new(|| {})
    }

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/boxes.ttf")
    }

    #[test]
    fn saturated_or_expired_requests_are_pending_not_misses() {
        let (finish, wait) = mpsc::channel();
        let lookup = watch(
            move || {
                wait.recv().unwrap();
                (Resolver::default(), None)
            },
            Default::default(),
            || {},
        );
        std::thread::scope(|scope| {
            let lookup = &lookup;
            let callers: Vec<_> = (0..16)
                .map(|_| scope.spawn(move || lookup(&query(b"Arial", 'Б', None))))
                .collect();
            for call in callers {
                assert!(matches!(call.join().unwrap(), Poll::Pending));
            }
        });
        finish.send(()).unwrap();
    }

    #[test]
    fn deferred_read_notifies_once_in_either_order() {
        for order in [[1, 2], [2, 1]] {
            let (tx, rx) = mpsc::channel();
            let notify: Notify = Arc::new(move || tx.send(()).unwrap());
            let state = AtomicU8::new(0);
            signal(&state, order[0], &notify);
            assert!(rx.try_recv().is_err());
            signal(&state, order[1], &notify);
            rx.try_recv().unwrap();
            signal(&state, 1, &notify);
            signal(&state, 2, &notify);
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn a_late_root_completes_the_list_while_another_root_waits() {
        let (tx, rx) = mpsc::channel();
        tx.send((1, Paths::from([("msmincho.ttc".into(), vec![fixture()])])))
            .unwrap();
        let (wake, notices) = mpsc::channel();
        let lookup = watch(
            move || Resolver::snapshot(3, rx),
            Arc::new(AtomicBool::new(true)),
            move || wake.send(()).unwrap(),
        );
        let local = query(b"MS-Mincho", '日', None);
        let mut vertical = query(b"SourceHanSansSC", '日', None);
        vertical.vertical = true;
        notices.recv_timeout(Duration::from_secs(3)).unwrap();
        let Poll::Ready(Some(early)) = lookup(&local) else {
            panic!("local font unavailable")
        };
        assert!(early.pending && !early.uncertain);
        let Poll::Ready(Some(fallback)) = lookup(&vertical) else {
            panic!("fallback unavailable")
        };
        assert!(fallback.pending && fallback.uncertain);
        tx.send((0, Paths::from([("simhei.ttf".into(), vec![fixture()])])))
            .unwrap();
        notices.recv_timeout(Duration::from_secs(3)).unwrap();
        let Poll::Ready(Some(final_form)) = lookup(&vertical) else {
            panic!("late font unavailable")
        };
        assert!(final_form.pending && !final_form.uncertain);
        tx.send((2, Paths::new())).unwrap();
        drop(tx);
        notices.recv_timeout(Duration::from_secs(3)).unwrap();
        let Poll::Ready(Some(final_form)) = lookup(&vertical) else {
            panic!("completed font unavailable")
        };
        assert!(!final_form.pending && !final_form.uncertain);
        assert!(notices.try_recv().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_never_opens_does_not_hold_the_caller() {
        // Model an enumerated regular file whose mount goes away before open.
        let pipe = env::temp_dir().join(format!("stalled-font-{}", std::process::id()));
        assert!(std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success());
        let path = pipe.clone();
        let (tx, rx) = mpsc::channel();
        let lookup = watch(
            move || {
                (
                    Resolver {
                        roots: vec![Paths::from([
                            ("arial.ttf".into(), vec![path]),
                            ("verdana.ttf".into(), vec![fixture()]),
                        ])],
                        ..Resolver::default()
                    },
                    None,
                )
            },
            Default::default(),
            move || tx.send(()).unwrap(),
        );
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let (done, result) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            done.send(lookup(&query(b"Arial", 'Б', None))).unwrap();
            assert!(matches!(
                lookup(&query(b"Verdana", 'Б', None)),
                Poll::Ready(Some(_))
            ));
        });
        // The lookup must return before any writer releases the blocked open.
        let answer = result.recv_timeout(Duration::from_secs(3));
        assert!(match answer.unwrap() {
            Poll::Pending => true,
            Poll::Ready(Some(glyph)) => glyph.pending,
            Poll::Ready(None) => false,
        });
        caller.join().unwrap();
        let _release = File::options().read(true).write(true).open(&pipe).unwrap();
        std::fs::remove_file(pipe).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn three_stalled_font_paths_leave_room_for_a_local_font() {
        for (grouped, same_root) in [(true, true), (false, true), (false, false)] {
            let folder = env::temp_dir().join(format!(
                "stalled-font-roots-{}-{grouped}-{same_root}",
                std::process::id()
            ));
            std::fs::create_dir_all(&folder).unwrap();
            let pipes: Vec<_> = ["arial.ttf", "verdana.ttf", "calibri.ttf"]
                .iter()
                .map(|name| {
                    let parent = if grouped {
                        folder.clone()
                    } else {
                        folder.join(name)
                    };
                    std::fs::create_dir_all(&parent).unwrap();
                    let path = parent.join(name);
                    assert!(std::process::Command::new("mkfifo")
                        .arg(&path)
                        .status()
                        .unwrap()
                        .success());
                    path
                })
                .collect();
            let roots = if same_root {
                vec![Paths::from([("arial.ttf".into(), pipes.clone())])]
            } else {
                pipes
                    .iter()
                    .map(|path| Paths::from([("arial.ttf".into(), vec![path.clone()])]))
                    .collect()
            };
            let mut resolver = Resolver {
                roots,
                ..Resolver::default()
            };
            for _ in 0..3 {
                let _ = resolver.lookup(
                    &query(b"Arial", 'Б', None),
                    Instant::now() + Duration::from_millis(300),
                    &silent(),
                );
            }
            let opens = resolver.reads.len();
            let before = resolver.used();
            let healthy = folder.join("healthy");
            std::fs::create_dir_all(&healthy).unwrap();
            let healthy = healthy.join("arial.ttf");
            std::fs::copy(fixture(), &healthy).unwrap();
            if same_root {
                resolver.roots[0]
                    .get_mut("arial.ttf")
                    .unwrap()
                    .push(healthy);
            } else {
                resolver
                    .roots
                    .push(Paths::from([("arial.ttf".into(), vec![healthy])]));
            }
            resolver.orders.clear();
            let result = resolver.lookup(
                &query(b"Arial", 'Б', None),
                Instant::now() + Duration::from_secs(3),
                &silent(),
            );
            let _release: Vec<_> = pipes
                .iter()
                .map(|p| File::options().read(true).write(true).open(p).unwrap())
                .collect();
            std::fs::remove_dir_all(folder).unwrap();
            assert_eq!(opens, if grouped { 1 } else { 3 });
            assert_eq!(
                before, 0,
                "stalled opens must not charge the backing budget"
            );
            assert!(matches!(result.0, Poll::Ready(Some(_))));
        }
    }

    #[test]
    fn damaged_or_missing_installations_do_not_hide_a_second_copy() {
        let root = env::temp_dir().join(format!("font-copies-{}", std::process::id()));
        for name in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        std::fs::write(root.join("a/arial.ttf"), b"damaged").unwrap();
        std::fs::copy(fixture(), root.join("c/arial.ttf")).unwrap();
        let mut resolver = Resolver::new(vec![root.clone()]).0;
        resolved(resolver.lookup(
            &query(b"Arial", 'Б', None),
            Instant::now() + Duration::from_secs(3),
            &silent(),
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_glyphs_keep_counting_after_cache_eviction() {
        let root = env::temp_dir().join(format!("font-live-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let fonts = [
            ("Arial", "arial.ttf"),
            ("Verdana", "verdana.ttf"),
            ("Calibri", "calibri.ttf"),
            ("Georgia", "georgia.ttf"),
        ];
        for (_, file) in fonts {
            let path = root.join(file);
            std::fs::copy(fixture(), &path).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(25 << 20)
                .unwrap();
        }
        let mut resolver = Resolver::new(vec![root.clone()]).0;
        let mut held = Vec::new();
        for (name, _) in &fonts[..3] {
            held.push(resolved(resolver.lookup(
                &query(name.as_bytes(), 'Б', None),
                Instant::now() + Duration::from_secs(3),
                &silent(),
            )));
        }
        let _ = resolver.lookup(
            &query(b"Georgia", 'Б', None),
            Instant::now() + Duration::from_secs(3),
            &silent(),
        );
        assert!(!resolver.files.contains_key(&root.join("georgia.ttf")));
        drop(held);
        let _ = resolver.lookup(
            &query(b"Georgia", 'Б', None),
            Instant::now() + Duration::from_secs(3),
            &silent(),
        );
        assert!(resolver
            .files
            .get(&root.join("georgia.ttf"))
            .is_some_and(Option::is_some));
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
        let (tx, rx) = mpsc::channel();
        let folder = root.clone();
        let lookup = watch(
            move || Resolver::new(vec![folder]),
            Default::default(),
            move || tx.send(()).unwrap(),
        );
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // Four 25 MiB fonts evict the first face. A slow read may arrive late.
        for (name, _) in families.into_iter().chain([families[0]]) {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match lookup(&query(name.as_bytes(), 'Б', None)) {
                    Poll::Ready(Some(glyph)) if !glyph.pending => break,
                    Poll::Ready(None) => panic!("font unavailable"),
                    _ => rx
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap(),
                }
            }
        }
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    if a == b || b == c || a == c {
                        continue;
                    }
                    let mut resolver = Resolver::new(vec![root.clone()]).0;
                    for i in [a, b, c, 6 - a - b - c] {
                        let (name, file) = families[i];
                        resolved(resolver.lookup(
                            &query(name.as_bytes(), 'Б', None),
                            Instant::now() + Duration::from_secs(3),
                            &silent(),
                        ));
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
