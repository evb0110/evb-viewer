//! `evb-viewer-next --djvu-check FIXTURES LOG` runs workloads P05 and P06 of
//! docs/gpui-migration.md through DjVu view sessions against the real engine,
//! with no window, and writes one JSON line per step to LOG. FIXTURES is the
//! repository's `tests/fixtures`. Every composed page is compared with the
//! `djvu-read` job's full-page render at the same size, the M06 oracle.
use crate::{
    djvu,
    engine::{self, DjvuCounters, DjvuDocument, Error, Reply},
    session::{DjvuTileRequest, Session},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// The tile side the check cuts pages into.
const TILE: u32 = 512;
/// The view width a page is fitted to.
const VIEW_WIDTH: u32 = 900;
const THUMBNAIL_WIDTH: u32 = 120;
/// The engine's retention budget for converted pages.
const RETAIN_BUDGET: u64 = 128 << 20;

fn milliseconds(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1e5).round() / 100.0
}

/// One open DjVu document and the inputs its oracle needs.
struct Book {
    path: PathBuf,
    session: Session,
    document: DjvuDocument,
    components: Vec<engine::ComponentGrant>,
    generation: u64,
}

/// A page as the view shows it: device size after rotation.
#[derive(Clone, Copy)]
struct View {
    page: u32,
    width: u32,
    height: u32,
    rotation: u16,
}

struct Composed {
    rgba: Vec<u8>,
    tiles: usize,
    counters: DjvuCounters,
    ms: f64,
}

impl Book {
    fn open(path: PathBuf) -> Result<Self, Error> {
        let djvu::Opened {
            session,
            document,
            grants,
            ..
        } = djvu::open(path.clone(), "djvu-check".into(), REPLY_TIMEOUT)?;
        Ok(Self {
            path,
            session,
            document,
            components: grants,
            generation: 0,
        })
    }

    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Upright size of `page`, fitted to `width` after `rotation`.
    fn fit(&self, page: u32, width: u32, rotation: u16) -> Result<View, Error> {
        let size = self.document.pages[page as usize - 1]
            .as_ref()
            .ok_or_else(|| Error::new("check", format!("page {page} has no size")))?;
        let (across, down) = match rotation {
            90 | 270 => (size.height, size.width),
            _ => (size.width, size.height),
        };
        let height = (u64::from(down) * u64::from(width)).div_ceil(u64::from(across));
        Ok(View {
            page,
            width,
            height: u32::try_from(height).map_err(|error| Error::new("check", error))?,
            rotation,
        })
    }

    /// Requests every tile of the view at once, then places the replies.
    fn compose(&mut self, view: View) -> Result<Composed, Error> {
        let generation = self.next_generation();
        let started = Instant::now();
        let mut rects = Vec::new();
        for y in (0..view.height).step_by(TILE as usize) {
            for x in (0..view.width).step_by(TILE as usize) {
                let rect = [x, y, TILE.min(view.width - x), TILE.min(view.height - y)];
                self.session.render_djvu(DjvuTileRequest {
                    generation,
                    page: view.page,
                    width: view.width,
                    height: view.height,
                    rotation: view.rotation,
                    rect,
                })?;
                rects.push(rect);
            }
        }
        let stride = view.width as usize * 4;
        let mut rgba = vec![0; stride * view.height as usize];
        let mut counters = DjvuCounters::default();
        for _ in &rects {
            let Reply::DjvuTile(tile) = djvu::answer(&mut self.session, REPLY_TIMEOUT)? else {
                return Err(Error::new("protocol", "expected a DjVu tile"));
            };
            let [x, y, width, height] = tile.rect;
            if !rects.contains(&tile.rect) || tile.generation != generation || !tile.present {
                return Err(Error::new(
                    "check",
                    "a tile answered another request or has no layer",
                ));
            }
            let row = width as usize * 4;
            for line in 0..height as usize {
                let at = (y as usize + line) * stride + x as usize * 4;
                rgba[at..at + row].copy_from_slice(&tile.pixels[line * row..][..row]);
            }
            counters = tile.counters;
        }
        Ok(Composed {
            rgba,
            tiles: rects.len(),
            counters,
            ms: milliseconds(started.elapsed()),
        })
    }

    /// The `djvu-read` render of the whole page at the view's upright size,
    /// rotated into display RGBA.
    fn oracle(&self, view: View) -> Result<Vec<u8>, Error> {
        let (width, height) = match view.rotation {
            90 | 270 => (view.height, view.width),
            _ => (view.width, view.height),
        };
        let inputs: Vec<&Path> = std::iter::once(self.path.as_path())
            .chain(self.components.iter().map(|grant| grant.path.as_path()))
            .collect();
        let names: Vec<&str> = self
            .components
            .iter()
            .map(|grant| grant.name.as_str())
            .collect();
        let scratch = engine::Scratch::create()?;
        let result = engine::run(
            &inputs,
            &scratch,
            json!({"kind": "djvu-read", "options": {
                "components": names,
                "task": {
                    "op": "render-page", "pageNumber": view.page, "format": "ppm",
                    "targetWidthPx": width, "targetHeightPx": height,
                },
            }}),
        )?;
        let output = result
            .output
            .ok_or_else(|| Error::new("check", "the oracle wrote no page"))?;
        let ppm = fs::read(output)?;
        let header = format!("P6\n{width} {height}\n255\n");
        let rgb = ppm
            .strip_prefix(header.as_bytes())
            .ok_or_else(|| Error::new("check", "the oracle page has another size"))?;
        Ok(rotate(rgb, width as usize, height as usize, view.rotation))
    }

    fn read(&mut self, task: Value) -> Result<Value, Error> {
        let generation = self.next_generation();
        self.session.read_djvu(generation, task)?;
        match djvu::answer(&mut self.session, REPLY_TIMEOUT)? {
            Reply::Data {
                data: Some(data), ..
            } => Ok(data),
            reply => Err(Error::new(
                "protocol",
                format!("expected data, got {reply:?}"),
            )),
        }
    }

    /// One small tile of `page`, as a result rather than an error.
    fn probe(&mut self, page: u32) -> Result<Result<DjvuCounters, Error>, Error> {
        let generation = self.next_generation();
        self.session.render_djvu(DjvuTileRequest {
            generation,
            page,
            width: 64,
            height: 64,
            rotation: 0,
            rect: [0, 0, 32, 32],
        })?;
        match self.session.next(REPLY_TIMEOUT) {
            None => Err(Error::new("timeout", "no reply from the view process")),
            Some(Err(error)) => Err(error),
            Some(Ok(Reply::Failed { error, .. })) => Ok(Err(error)),
            Some(Ok(Reply::DjvuTile(tile))) => Ok(Ok(tile.counters)),
            Some(Ok(reply)) => Err(Error::new("protocol", format!("unexpected {reply:?}"))),
        }
    }

    fn close(self) -> Result<(), Error> {
        self.session.close()
    }
}

/// Rotates upright RGB clockwise into display RGBA.
fn rotate(rgb: &[u8], width: usize, height: usize, rotation: u16) -> Vec<u8> {
    let display_width = if rotation.is_multiple_of(180) {
        width
    } else {
        height
    };
    let mut rgba = vec![0; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let (dx, dy) = match rotation {
                90 => (height - 1 - y, x),
                180 => (width - 1 - x, height - 1 - y),
                270 => (y, width - 1 - x),
                _ => (x, y),
            };
            let at = (dy * display_width + dx) * 4;
            rgba[at..at + 3].copy_from_slice(&rgb[(y * width + x) * 3..][..3]);
            rgba[at + 3] = 255;
        }
    }
    rgba
}

struct Log {
    file: File,
    failures: Vec<String>,
}

impl Log {
    fn record(&mut self, line: Value) -> Result<(), Error> {
        Ok(writeln!(self.file, "{line}")?)
    }

    fn expect(&mut self, ok: bool, what: impl Into<String>) {
        if !ok {
            self.failures.push(what.into());
        }
    }
}

pub fn run(fixtures: PathBuf, log: PathBuf) -> Result<(), Error> {
    let mut log = Log {
        file: File::create(log)?,
        failures: Vec::new(),
    };
    let scratch =
        std::env::temp_dir().join(format!("evb-viewer-next-djvu-check-{}", std::process::id()));
    let result = p05(&fixtures, &mut log).and_then(|()| p06(&fixtures, &scratch, &mut log));
    let _ = fs::remove_dir_all(&scratch);
    let error = match result {
        Err(error) => Some(error.to_string()),
        Ok(()) if !log.failures.is_empty() => Some(log.failures.join("; ")),
        Ok(()) => None,
    };
    let summary = json!({"check": "summary", "passed": error.is_none(), "error": error});
    log.record(summary)?;
    match error {
        Some(error) => Err(Error::new("check", error)),
        None => Ok(()),
    }
}

/// Composes `view`, compares it with the oracle and logs the step.
fn step(book: &mut Book, log: &mut Log, name: &str, view: View) -> Result<Composed, Error> {
    let composed = book.compose(view)?;
    let matches = composed.rgba == book.oracle(view)?;
    log.expect(
        matches,
        format!("{name}: page {} differs from the oracle", view.page),
    );
    log.record(json!({
        "check": name,
        "page": view.page,
        "size": [view.width, view.height],
        "rotation": view.rotation,
        "tiles": composed.tiles,
        "ms": composed.ms,
        "matchesOracle": matches,
        "counters": counters(&composed.counters),
    }))?;
    Ok(composed)
}

fn counters(counters: &DjvuCounters) -> Value {
    json!({
        "epoch": counters.epoch,
        "componentReads": counters.component_reads,
        "decodes": counters.decodes,
        "retainedBytes": counters.retained_bytes,
    })
}

/// P05: Eusebius, jump 1→17→80→1, rotate, switch to a spread, expand
/// thumbnails, then a native-size crop for mask detail.
fn p05(fixtures: &Path, log: &mut Log) -> Result<(), Error> {
    let path = fixtures.join("electron/djvu-fixtures/eusebius-syriac-1898-80-pages.djvu");
    let started = Instant::now();
    let mut book = Book::open(path)?;
    let open_ms = milliseconds(started.elapsed());
    let count = book.document.page_count;
    log.expect(count == 80, format!("P05 opened {count} pages"));
    log.expect(
        book.document.pages.iter().all(Option::is_some),
        "P05: a page has no size",
    );
    log.record(json!({
        "check": "p05-open", "ms": open_ms, "pageCount": count,
        "docType": book.document.doc_type, "epoch": book.document.epoch,
    }))?;

    let mut decodes = 0;
    for (index, page) in [1, 17, 80, 1].into_iter().enumerate() {
        let view = book.fit(page, VIEW_WIDTH, 0)?;
        let composed = step(&mut book, log, "p05-jump", view)?;
        // A return to page 1 is served from its retained conversion.
        let expected = if index == 3 { 0 } else { 1 };
        let spent = composed.counters.decodes - decodes;
        log.expect(
            spent == expected,
            format!("P05 jump to {page} decoded {spent} times"),
        );
        decodes = composed.counters.decodes;
    }

    let view = book.fit(1, VIEW_WIDTH, 90)?;
    step(&mut book, log, "p05-rotate", view)?;

    for page in [2, 3] {
        let view = book.fit(page, VIEW_WIDTH / 2, 0)?;
        step(&mut book, log, "p05-spread", view)?;
    }

    let started = Instant::now();
    let mut peak = 0;
    let mut last = DjvuCounters::default();
    for page in 1..=count {
        let view = book.fit(page, THUMBNAIL_WIDTH, 0)?;
        let composed = if [1, 40, 80].contains(&page) {
            step(&mut book, log, "p05-thumbnail", view)?
        } else {
            book.compose(view)?
        };
        peak = peak.max(composed.counters.retained_bytes);
        last = composed.counters;
    }
    log.expect(
        peak <= RETAIN_BUDGET,
        format!("P05 thumbnails retained {peak} bytes"),
    );
    log.record(json!({
        "check": "p05-thumbnails", "pages": count, "ms": milliseconds(started.elapsed()),
        "peakRetainedBytes": peak, "counters": counters(&last),
    }))?;

    // Mask detail: the centre of page 17 at its native size.
    let native = book.document.pages[16]
        .as_ref()
        .map(|size| (size.width, size.height))
        .unwrap_or_default();
    let generation = book.next_generation();
    let rect = [native.0 / 2 - TILE / 2, native.1 / 2 - TILE / 2, TILE, TILE];
    let started = Instant::now();
    book.session.render_djvu(DjvuTileRequest {
        generation,
        page: 17,
        width: native.0,
        height: native.1,
        rotation: 0,
        rect,
    })?;
    let Reply::DjvuTile(tile) = djvu::answer(&mut book.session, REPLY_TIMEOUT)? else {
        return Err(Error::new("protocol", "expected a DjVu tile"));
    };
    let ms = milliseconds(started.elapsed());
    let full = book.oracle(View {
        page: 17,
        width: native.0,
        height: native.1,
        rotation: 0,
    })?;
    let row = TILE as usize * 4;
    let crop: Vec<u8> = (0..TILE as usize)
        .flat_map(|line| {
            let at = ((rect[1] as usize + line) * native.0 as usize + rect[0] as usize) * 4;
            full[at..at + row].iter().copied()
        })
        .collect();
    let dark = crop
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[0] < 128)
        .count();
    let matches = tile.pixels == crop;
    log.expect(matches, "P05 detail differs from the oracle");
    log.expect(dark > 0, "P05 detail has no ink");
    log.record(json!({
        "check": "p05-detail", "page": 17, "native": [native.0, native.1], "rect": rect,
        "ms": ms, "matchesOracle": matches, "darkPixels": dark,
        "counters": counters(&tile.counters),
    }))?;

    book.session.release()?;
    let Reply::Released = djvu::answer(&mut book.session, REPLY_TIMEOUT)? else {
        return Err(Error::new("protocol", "expected released"));
    };
    let view = book.fit(1, THUMBNAIL_WIDTH, 0)?;
    let after = book.compose(view)?;
    let one = u64::from(view.width) * u64::from(view.height) * 3;
    log.expect(
        after.counters.retained_bytes == one,
        format!(
            "P05 release left {} bytes retained",
            after.counters.retained_bytes
        ),
    );
    log.record(json!({"check": "p05-release", "counters": counters(&after.counters)}))?;
    book.close()
}

fn words(data: &Value) -> Vec<String> {
    data["value"]["zones"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|zone| zone["type"] == "word")
        .filter_map(|zone| zone["text"].as_str().map(str::to_owned))
        .collect()
}

/// Page-one text and an empty page two, through one open book.
fn text(book: &mut Book, log: &mut Log, name: &str) -> Result<(), Error> {
    let first = book.read(json!({"op": "page-text", "pageNumber": 1, "includeZones": true}))?;
    let second = book.read(json!({"op": "page-text", "pageNumber": 2, "includeZones": true}))?;
    let (first_words, second_words) = (words(&first), words(&second));
    log.expect(
        first_words == ["djvuwin"],
        format!("{name}: page 1 words {first_words:?}"),
    );
    log.expect(
        second_words.is_empty() && second["value"]["zones"] == json!([]),
        format!("{name}: page 2 has zones"),
    );
    log.record(json!({
        "check": name, "page1Words": first_words, "page1Zones": first["value"]["zones"],
        "page2Zones": second["value"]["zones"],
    }))
}

/// P06: bundled, indirect and bookmarked controls of appendix C, then one
/// sibling removed on a copy.
fn p06(fixtures: &Path, scratch: &Path, log: &mut Log) -> Result<(), Error> {
    let sources = fixtures.join("djvu/sources");

    let mut book = Book::open(sources.join("searchable-mixed-dpi.djvu"))?;
    text(&mut book, log, "p06-bundled-text")?;
    book.close()?;

    let mut book = Book::open(sources.join("indirect/index.djvu"))?;
    log.expect(
        book.document.doc_type == "indirect" && book.document.pages.iter().all(Option::is_some),
        "P06 indirect: not every page is sized",
    );
    text(&mut book, log, "p06-indirect-text")?;
    for page in [1, 2] {
        let view = book.fit(page, 320, 0)?;
        step(&mut book, log, "p06-indirect-page", view)?;
    }
    book.close()?;

    let mut book = Book::open(sources.join("bookmark-component-ids.djvu"))?;
    let outline = book.read(json!({"op": "outline"}))?;
    let target = outline["value"]["raw"][1]["url"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let index = outline["value"]["pageComponents"][target.trim_start_matches('#')].as_u64();
    let page = index.map(|index| index + 1);
    log.expect(
        target == "#p0002.djvu" && page == Some(2),
        format!("P06 bookmark {target:?} resolved to page {page:?}"),
    );
    let info = book.read(json!({"op": "page-info", "pageNumber": 2}))?;
    let view = book.fit(2, 320, 0)?;
    step(&mut book, log, "p06-bookmark-page", view)?;
    log.record(json!({
        "check": "p06-bookmark", "target": target, "page": page, "pageInfo": info["value"],
    }))?;
    book.close()?;

    // Remove one sibling of a copy while it is open, then reopen the copy.
    fs::create_dir_all(scratch)?;
    for name in ["index.djvu", "low-dpi.djvu", "high-dpi.djvu"] {
        fs::copy(sources.join("indirect").join(name), scratch.join(name))?;
    }
    let mut book = Book::open(scratch.join("index.djvu"))?;
    fs::remove_file(scratch.join("high-dpi.djvu"))?;
    let removed = book.probe(2)?;
    let kept = book.probe(1)?;
    log.expect(removed.is_err(), "P06: a removed sibling rendered");
    log.expect(kept.is_ok(), "P06: the session stopped serving page 1");
    book.close()?;
    let mut book = Book::open(scratch.join("index.djvu"))?;
    let sizeless = book.document.pages[1].is_none();
    let missing = book.probe(2)?;
    let served = book.probe(1)?;
    log.expect(sizeless, "P06: a missing sibling's page has a size");
    log.expect(missing.is_err(), "P06: a missing sibling rendered");
    log.expect(
        served.is_ok(),
        "P06: the reopened copy did not serve page 1",
    );
    log.record(json!({
        "check": "p06-removed-sibling",
        "whileOpen": removed.err().map(|error| error.to_string()),
        "pageOneWhileOpen": kept.is_ok(),
        "reopenedPageTwoSized": !sizeless,
        "reopened": missing.err().map(|error| error.to_string()),
        "pageOneReopened": served.is_ok(),
    }))?;
    book.close()
}
