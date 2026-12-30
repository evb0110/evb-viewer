//! Lends installed fonts to PDF text whose font the file does not carry. The reader decides which
//! character is missing and where it stands. This finds a font that has it.

use evb_pdf_tile::{set_system_fonts, CjkCollection, SystemFont, SystemFontQuery};
use fontdb::{Database, Family, Query, Style, Weight, ID};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, PoisonError,
    },
};
use CjkCollection::{Japanese, Korean, SimplifiedChinese, TraditionalChinese};

/// The one list of this process. Nothing makes it before a page lacks a character.
static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();
/// A character was asked for before the list was there.
pub(crate) static ASKED_EARLY: AtomicBool = AtomicBool::new(false);

/// `wait` is for a job, whose output has to be complete. A view draws without the characters and
/// is told of the list by [`list`].
pub fn install(wait: bool) {
    set_system_fonts(Arc::new(move |query| {
        if !wait && FONTS.get().is_none() {
            ASKED_EARLY.store(true, Ordering::Relaxed);
            return None;
        }
        let fonts = FONTS.get_or_init(Fonts::installed);
        fonts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .find(query)
    }));
}

/// Makes the list on a thread of its own: a slow disk or thousands of fonts hold nobody.
pub(crate) fn list(listed: impl FnOnce() + Send + 'static) {
    // Without the thread the characters stay missing.
    let _ = std::thread::Builder::new().spawn(move || {
        FONTS.get_or_init(Fonts::installed);
        listed();
    });
}

/// What of a query chooses the font, whatever the character.
type Wanted = (Vec<u8>, Option<CjkCollection>, [bool; 4]);

#[derive(Default)]
struct Fonts {
    faces: Database,
    /// The faces to try, best first.
    choices: HashMap<Wanted, Arc<[ID]>>,
    /// The faces tried so far, for text that is bold or not.
    open: HashMap<(ID, bool), Option<SystemFont>>,
}

impl Fonts {
    fn installed() -> Mutex<Self> {
        let mut faces = Database::new();
        faces.load_system_fonts();
        Mutex::new(Self {
            faces,
            ..Self::default()
        })
    }

    fn find(&mut self, query: &SystemFontQuery) -> Option<SystemFont> {
        let style = [query.serif, query.bold, query.italic, query.fixed_pitch];
        let faces = &self.faces;
        let choices = self
            .choices
            .entry((query.name.clone(), query.collection, style))
            .or_insert_with(|| choices(faces, query))
            .clone();
        choices.iter().find_map(|&id| {
            let font = self.open.entry((id, query.bold)).or_insert_with(|| {
                let name = self.faces.face(id)?.post_script_name.clone();
                // SAFETY: the mapping is only read. Systems and installers replace a font file
                // instead of writing into it, and listing the faces has mapped the same files.
                let (data, _) = unsafe { self.faces.make_shared_face_data(id) }?;
                SystemFont::new(data, &name, if query.bold { 700. } else { 400. })
            });
            font.clone().filter(|font| font.has(query.character))
        })
    }
}

/// The font that the PDF names, then those for its script and style, then those with many signs.
fn choices(faces: &Database, query: &SystemFontQuery) -> Arc<[ID]> {
    let name = String::from_utf8_lossy(&query.name).to_lowercase();
    let name = name.split_once('+').map_or(&*name, |(_, name)| name);
    let plain = |name: &str| name.to_lowercase().replace([' ', '-'], "");
    let named = plain(name.split(',').next().unwrap_or(name));
    let named = faces.faces().find(|face| {
        plain(&face.post_script_name) == named
            || face
                .families
                .iter()
                .any(|(family, _)| plain(family) == named)
    });
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let serif = has(&["min", "song", "sun", "sung", "batang", "myeongjo", "times"])
        || query.serif && !has(&["gothic", "hei", "kaku", "sans", "arial"]);
    let [first, second] = if serif { [0, 1] } else { [1, 0] };
    let script = script(query.collection);
    named
        .and_then(|face| face.families.first())
        .map(|(family, _)| &**family)
        .into_iter()
        .chain(
            query
                .fixed_pitch
                .then_some(MONO)
                .into_iter()
                .flatten()
                .copied(),
        )
        .chain(
            [script[first], script[second], ANY]
                .into_iter()
                .flatten()
                .copied(),
        )
        .filter_map(|family| {
            faces.query(&Query {
                families: &[Family::Name(family)],
                weight: if query.bold {
                    Weight::BOLD
                } else {
                    Weight::NORMAL
                },
                style: if query.italic {
                    Style::Italic
                } else {
                    Style::Normal
                },
                ..Query::default()
            })
        })
        .collect()
}

/// Families with serifs and without, of macOS, Windows and Linux.
#[rustfmt::skip]
fn script(collection: Option<CjkCollection>) -> [&'static [&'static str]; 2] {
    match collection {
        Some(Japanese) => [
            &["Hiragino Mincho ProN", "Yu Mincho", "MS Mincho", "Noto Serif CJK JP", "IPAexMincho", "IPAMincho"],
            &["Hiragino Sans", "Yu Gothic", "Meiryo", "MS Gothic", "Noto Sans CJK JP", "IPAexGothic", "IPAGothic"],
        ],
        Some(SimplifiedChinese) => [
            &["Songti SC", "SimSun", "Noto Serif CJK SC", "AR PL UMing CN"],
            &["PingFang SC", "Heiti SC", "Microsoft YaHei", "SimHei", "Noto Sans CJK SC", "WenQuanYi Zen Hei", "WenQuanYi Micro Hei"],
        ],
        Some(TraditionalChinese) => [
            &["Songti TC", "MingLiU", "PMingLiU", "Noto Serif CJK TC", "AR PL UMing TW"],
            &["PingFang TC", "Heiti TC", "Microsoft JhengHei", "Noto Sans CJK TC"],
        ],
        Some(Korean) => [
            &["AppleMyungjo", "Batang", "Noto Serif CJK KR", "NanumMyeongjo"],
            &["Apple SD Gothic Neo", "Malgun Gothic", "Noto Sans CJK KR", "NanumGothic"],
        ],
        None => [
            &["Times New Roman", "Liberation Serif", "Noto Serif", "DejaVu Serif", "FreeSerif"],
            &["Arial", "Liberation Sans", "Noto Sans", "DejaVu Sans", "FreeSans"],
        ],
    }
}

const MONO: &[&str] = &["Courier New", "Liberation Mono", "DejaVu Sans Mono"];

/// Signs, and characters of a script that the PDF does not name.
#[rustfmt::skip]
const ANY: &[&str] = &[
    "Apple Symbols", "Segoe UI Symbol", "Noto Sans Symbols2", "Noto Sans Symbols 2", "Noto Sans Symbols",
    "Noto Sans Math", "DejaVu Sans", "Arial Unicode MS", "Hiragino Mincho ProN", "Songti SC",
    "Apple SD Gothic Neo", "MS Gothic", "SimSun", "Malgun Gothic", "Noto Sans CJK JP",
    "WenQuanYi Zen Hei", "Droid Sans Fallback", "Unifont",
];
