//! What a view shows of its annotations, drawn by GPUI over pages of the real engine. Run with
//! evb-engine beside the test executable and `EVB_PAGES_CHECK_DIR` naming a fresh folder, which also
//! receives a picture of each frame.

use super::{settling::tests::deliver_drawn, *};
use crate::{
    application::grant::Grant,
    djvu::answer,
    engine::{Reply, file_revision},
    pilot_edit::{PilotEdit, page_process_tests::write_pdf},
    session::{Session, TileRequest},
    store::Store,
    viewport::{
        Source,
        chrome::ChromeViewerHost,
        page_transform,
        tab::tests::{PAGE, install_app, test_tab},
    },
    workspace::document::SharedDocument,
};
use gpui::{
    AnyWindowHandle, AppContext as _, HeadlessAppContext, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PlatformInput, size,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Four pages of black text; the first also holds a red label.
fn sample(name: &str) -> PathBuf {
    let folder = PathBuf::from(std::env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let path = folder.join(format!("{name}.pdf"));
    let stream = |keys: &str, content: &str| {
        let length = content.len();
        format!("<< {keys} /Length {length} >>\nstream\n{content}\nendstream")
    };
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [6 0 R 7 0 R 8 0 R 9 0 R] /Count 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
        stream(
            "",
            "BT /F 26 Tf 34 TL 72 700 Td (Black text on white paper) Tj T* (stays black under a highlight) Tj ET",
        ),
        "<< /Type /Annot /Subtype /FreeText /Rect [72 560 332 600] /F 4 /NM (label) \
         /DA (/Helv 24 Tf 1 0 0 rg) /Contents (A saved red label) /AP << /N 10 0 R >> >>"
            .into(),
    ];
    for page in 0..4 {
        let annotations = if page == 0 { "/Annots [5 0 R]" } else { "" };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {annotations} \
             /Resources << /Font << /F 3 0 R >> >> /Contents 4 0 R >>"
        ));
    }
    objects.push(stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 260 40] /Resources << /Font << /F 3 0 R >> >>",
        "BT /F 24 Tf 1 0 0 rg 4 12 Td (A saved red label) Tj ET",
    ));
    write_pdf(&path, objects);
    path
}

fn edits(path: &Path) -> PilotEdit {
    let store = Store::open(&path.with_extension("store")).unwrap();
    let mut edits = PilotEdit::new(path.to_owned(), Some(store));
    let saved = PilotEdit::read_annotations(path).unwrap();
    edits.import(saved, &file_revision(path).unwrap()).unwrap();
    edits
}

struct Shown {
    window: AnyWindowHandle,
    // Before the app: it checks that no handle outlives it.
    view: gpui::Entity<Viewer>,
    cx: HeadlessAppContext,
    engine: Session,
    path: PathBuf,
}

impl Shown {
    fn open(path: PathBuf, edits: PilotEdit) -> Self {
        let revision = file_revision(&path).unwrap();
        let mut engine = Session::open(path.clone(), revision.clone()).unwrap();
        assert!(matches!(answer(&mut engine, WAIT).unwrap(), Reply::Opened));
        let mut cx = HeadlessAppContext::with_platform(
            crate::field::test_text_system(),
            Arc::new(crate::ui::Assets),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|cx| {
            install_app(None, None, cx);
            crate::field::install(cx);
        });
        let grant = Grant::acquire(path.clone()).unwrap();
        let mut view = None;
        let window = cx
            .open_window(size(px(900.), px(700.)), |window, cx| {
                let shared = cx
                    .new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
                let viewer = cx.new(|cx| {
                    let mut viewer = test_tab("pictures", shared, &grant, window, cx);
                    viewer.document.as_mut().unwrap().revision = revision.into();
                    viewer
                });
                view = Some(viewer.clone());
                cx.new(|cx| ChromeViewerHost::new(viewer, window, cx))
            })
            .unwrap();
        let mut shown = Self {
            cx,
            window: window.into(),
            view: view.unwrap(),
            engine,
            path,
        };
        shown.draw();
        shown
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Viewer, &mut Context<Viewer>) -> R) -> R {
        let view = &self.view;
        self.cx.update(|cx| {
            view.update(cx, |viewer, cx| {
                cx.notify();
                f(viewer, cx)
            })
        })
    }

    /// Draws until every tile the view asks for is there.
    fn draw(&mut self) {
        for _ in 0..3 {
            self.update(|_, _| ());
            self.cx.run_until_parked();
            self.cx
                .update_window(self.window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            let engine = &mut self.engine;
            let view = &self.view;
            self.cx.update(|cx| {
                view.update(cx, |viewer, _| {
                    deliver_drawn(viewer, |doc, key| tile(engine, doc, key));
                })
            });
        }
    }

    /// The window's pixels, also written beside the sample.
    fn picture(&mut self, name: &str) -> image::RgbaImage {
        self.draw();
        let picture = self.cx.capture_screenshot(self.window).unwrap();
        let file = format!("{}-{name}.png", self.path.file_stem().unwrap().display());
        picture.save(self.path.with_file_name(file)).unwrap();
        picture
    }

    /// A place on page 1, in window pixels.
    fn at(&mut self, x: f64, y: f64) -> Point<Pixels> {
        self.update(|viewer, _| {
            let page = viewer.document.as_ref().unwrap().text.placement(1).unwrap();
            let page = page.bounds;
            page.origin + point(page.size.width * x as f32, page.size.height * y as f32)
        })
    }

    fn send(&mut self, input: PlatformInput) {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.dispatch_event(input, cx);
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn press(&mut self, position: Point<Pixels>) {
        self.drag(position, None);
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        }));
    }

    fn drag(&mut self, position: Point<Pixels>, pressed_button: Option<MouseButton>) {
        self.send(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button,
            ..Default::default()
        }));
    }

    fn release(&mut self, position: Point<Pixels>) {
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        }));
    }
}

const WAIT: Duration = Duration::from_secs(60);

/// One tile of the page with its edits, as the view asks the engine for it.
fn tile(engine: &mut Session, doc: &Document, key: &crate::tiles::TileKey) -> image::RgbaImage {
    let previews: Vec<_> = doc
        .previews
        .iter()
        .map(|it| (it.digest.as_str(), it.document.as_str()))
        .collect();
    while !engine.prepare_appearances(&previews).unwrap() {
        let reply = answer(engine, WAIT).unwrap();
        assert!(matches!(reply, Reply::Interned(_)), "{reply:?}");
    }
    let page = doc.pages[key.page as usize - 1];
    let scale = f64::from_bits(key.scale);
    let (mut matrix, _, _) = page_transform(page.view_box, page.user_unit, scale, key.rotation);
    matrix[4] -= f64::from(key.rect[0]);
    matrix[5] -= f64::from(key.rect[1]);
    let Source::Pdf(plain) = &doc.source else {
        unreachable!()
    };
    let edited = doc.changed_pages.get(&key.page);
    engine
        .render(TileRequest {
            generation: 0,
            page: key.page,
            matrix,
            width: key.rect[2],
            height: key.rect[3],
            preview: false,
            view: None,
            opaque: true,
            slice: edited.map_or(plain, |(slice, _)| slice).clone(),
        })
        .unwrap();
    let Reply::Tile(mut tile) = answer(engine, WAIT).unwrap() else {
        panic!("no tile")
    };
    crate::viewport::rgba_to_bgra(&mut tile.pixels);
    image::RgbaImage::from_raw(tile.width, tile.height, tile.pixels).unwrap()
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"
)]
#[cfg_attr(
    windows,
    ignore = "requires a headless picture renderer (unavailable on Windows)"
)]
fn an_unsaved_highlight_looks_like_the_saved_one() {
    let line = |top: f64| [70., top, 440., top, 70., top - 32., 440., top - 32.];
    let highlight = |edits: &mut PilotEdit| {
        edits.highlight(0, PAGE, &[line(724.), line(690.)]).unwrap();
    };
    let path = sample("highlight-unsaved");
    let mut edited = edits(&path);
    highlight(&mut edited);
    let mut unsaved = Shown::open(path, edited);
    let before = unsaved.picture("page");

    let path = sample("highlight-saved");
    let mut edited = edits(&path);
    highlight(&mut edited);
    let revision = file_revision(&path).unwrap();
    edited.save(None, &revision, &[PAGE; 4]).unwrap();
    let edited = edits(&path);
    let mut saved = Shown::open(path, edited);
    let after = saved.picture("page");

    let [from, to] = [saved.at(0.05, 0.05), saved.at(0.8, 0.2)]
        .map(|p| [p.x, p.y].map(|at| (f32::from(at) * 2.) as u32));
    let mut other = 0;
    for y in from[1]..to[1] {
        for x in from[0]..to[0] {
            // The engine draws the outermost pixels of a saved highlight fainter than they are covered,
            // so a pixel may have any colour between those around it.
            let around: Vec<_> = (y - 1..=y + 1)
                .flat_map(|y| (x - 1..=x + 1).map(move |x| (x, y)))
                .map(|(x, y)| after.get_pixel(x, y).0)
                .collect();
            let shown = before.get_pixel(x, y).0;
            other += u32::from((0..3).any(|channel| {
                let channels = around.iter().map(|pixel| pixel[channel]);
                let (low, high) = (channels.clone().min().unwrap(), channels.max().unwrap());
                shown[channel] < low.saturating_sub(8) || shown[channel] > high.saturating_add(8)
            }));
        }
    }
    let all = (to[0] - from[0]) * (to[1] - from[1]);
    assert!(other * 1000 < all, "{other} of {all} pixels change on Save");
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"
)]
#[cfg_attr(
    windows,
    ignore = "requires a headless picture renderer (unavailable on Windows)"
)]
fn a_dragged_label_shows_its_text() {
    let path = sample("label");
    let edited = edits(&path);
    let mut shown = Shown::open(path, edited);
    // Pixels in the label's red, and the middle of their heights.
    let red = |picture: &image::RgbaImage| {
        let rows: Vec<u32> = picture
            .enumerate_pixels()
            .filter(|(_, _, pixel)| pixel.0[0] > 200 && pixel.0[1] < 60 && pixel.0[2] < 60)
            .map(|(_, y, _)| y)
            .collect();
        (rows.len(), rows.get(rows.len() / 2).copied().unwrap_or(0))
    };
    let (count, row) = red(&shown.picture("1-at-rest"));
    assert!(count > 500, "the page shows no red label");
    let start = shown.at(200. / 612., 212. / 792.);
    let to = start + point(px(60.), px(90.));
    shown.press(start);
    shown.drag(to, Some(MouseButton::Left));
    let (moving, moved) = red(&shown.picture("2-dragged"));
    assert!(moving * 10 > count * 9, "{moving} of {count} red pixels");
    assert!(moved.abs_diff(row + 180) <= 2, "from {row} to {moved}");
    shown.release(to);
    let (dropped, _) = red(&shown.picture("3-dropped"));
    // The app sets the moved label again in its own font.
    assert!(dropped * 2 > count, "{dropped} of {count} red pixels");
}
