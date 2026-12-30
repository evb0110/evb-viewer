//! Hide margins: a book without the empty paper around its print. A sample of the pages gives the book
//! one common box, so no page changes its size on screen later. The box slides to the print of each
//! page. A page whose print does not fit, or is not known, is shown whole inside it.
use super::*;
use crate::{
    layout::{Affinity, Rect},
    pilot_edit::kinds::handles::Frame,
};

/// Pages measured before the book gets its box, spread over all of it.
const SAMPLE: usize = 16;
/// The share of the sample whose print may be too large for the box.
const DROPPED: f64 = 0.1;
/// Paper kept around the print, in shares of the page's width and height.
const PADDING: [f64; 2] = [0.015, 0.01];
/// A box wider than this share of the page is not worth a change.
const WORTH: f64 = 0.95;
/// A page this much larger or smaller than most keeps its own size.
const ODD_SIZE: f64 = 1.25;
const PICTURE_WIDTH: u32 = 512;

/// The paper beside the print (left, top, right and bottom, as shares of the page), and beside it and
/// every other mark, which can be a page number or a speck.
type Print = [[f64; 4]; 2];

/// The common box, as shares of the page, and its left and top on most pages.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crop {
    size: [f64; 2],
    usual: [f64; 2],
}

fn sorted(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut values: Vec<f64> = values.collect();
    values.sort_by(f64::total_cmp);
    values
}

impl Crop {
    /// None where the book does not gain enough.
    fn of(sample: &[Option<Print>]) -> Option<Self> {
        // An empty page says nothing about the print of the others.
        let mut printed: Vec<_> = sample.iter().flatten().map(|print| print[0]).collect();
        printed.retain(|p| p[0] + p[2] < 1.);
        let count = printed.len();
        if count == 0 || count < sample.len().min(4) {
            return None;
        }
        let axis = |i: usize| {
            let sizes = sorted(printed.iter().map(|p| 1. - p[i] - p[i + 2]));
            let size = sizes[(count as f64 * (1. - DROPPED)) as usize] + 2. * PADDING[i];
            let size = size.min(1.);
            let middles = sorted(printed.iter().map(|p| (p[i] + 1. - p[i + 2]) / 2.));
            let usual = (middles[count / 2] - size / 2.).min(1. - size).max(0.);
            (size, usual)
        };
        let ((width, left), (height, top)) = (axis(0), axis(1));
        (width <= WORTH).then_some(Self {
            size: [width, height],
            usual: [left, top],
        })
    }

    /// The box on a page, nearest to its usual place, if it can show all marks.
    fn around(&self, [_, marks]: Print) -> Option<[f64; 4]> {
        let axis = |i: usize| {
            let (size, padding) = (self.size[i], PADDING[i] / 2.);
            let (start, end) = (marks[i] - padding, 1. - marks[i + 2] + padding);
            let at = (self.usual[i].min(start).max(end - size)).clamp(0., 1. - size);
            (end - start <= size + 1e-9).then_some((at, at + size))
        };
        let ((left, right), (top, bottom)) = (axis(0)?, axis(1)?);
        Some([left, top, right, bottom])
    }

    /// The size on screen of every page.
    fn boxes(&self, pages: &[PageBox]) -> Vec<PageBox> {
        let size = |page: &PageBox| <[f64; 2]>::from(page.turned_size(0));
        let most = [0, 1].map(|i| sorted(pages.iter().map(|page| size(page)[i]))[pages.len() / 2]);
        let mut boxes = pages.to_vec();
        for page in &mut boxes {
            let own = size(page);
            if (0..2).all(|i| own[i] < most[i] * ODD_SIZE && most[i] < own[i] * ODD_SIZE) {
                let [x0, y0, x1, y1] = &mut page.view_box;
                let turned = usize::from(page.rotation % 180 == 90);
                *x1 = *x0 + (*x1 - *x0) * self.size[turned];
                *y1 = *y0 + (*y1 - *y0) * self.size[1 - turned];
            }
        }
        boxes
    }
}

#[derive(Default)]
pub(super) struct Margins {
    pub(super) on: bool,
    /// The reader asked for it and waits for the box.
    asked_for: bool,
    /// The zoom number of the picture that stays until the page in its new size is there.
    pub(super) zoom_before: Option<i64>,
    /// What is known of each page: nothing yet, its print, or that it is to be shown whole.
    prints: Vec<Option<Option<Print>>>,
    /// Decided once, by the sample.
    crop: Option<Option<Crop>>,
    /// The size each page has on screen. Empty without a crop.
    boxes: Vec<PageBox>,
    asked: Option<usize>,
    /// The next reopen brings the pages in another order.
    pub(super) moved: bool,
}

impl Margins {
    /// The view shows `pages` now. `again` if they are the same book, saved or changed.
    pub(super) fn opened(&mut self, pages: &[PageBox], again: bool) {
        self.crop.take_if(|_| !again);
        self.asked_for &= again;
        let before = std::mem::take(&mut self.boxes);
        self.fit_boxes(pages);
        let moved = std::mem::take(&mut self.moved) || !again || before != self.boxes;
        if moved || self.prints.len() != pages.len() {
            self.prints = vec![None; pages.len()];
        }
        self.asked = None;
    }

    fn fit_boxes(&mut self, pages: &[PageBox]) {
        let crop = self.crop.flatten().filter(|_| !pages.is_empty());
        self.boxes = crop.map_or(Vec::new(), |crop| crop.boxes(pages));
    }

    pub(super) fn finding(&self) -> bool {
        self.asked_for && self.on
    }

    pub(super) fn boxes(&self) -> Option<&[PageBox]> {
        (self.on && !self.boxes.is_empty()).then_some(&self.boxes)
    }

    /// The pages, by number, the book gets its box from.
    fn sample(&self) -> impl Iterator<Item = usize> + use<> {
        let total = self.prints.len();
        let count = total.min(SAMPLE);
        (0..count).map(move |i| i * (total - 1) / (count - 1).max(1) + 1)
    }

    /// The page to measure next: this one, the sample, then ahead of the reader and just behind.
    fn next(&self, page: usize, forward: isize) -> Option<usize> {
        let unknown = |page: &usize| self.prints.get(page.wrapping_sub(1)) == Some(&None);
        match self.crop {
            _ if !self.on || self.asked.is_some() => None,
            None => std::iter::once(page).chain(self.sample()).find(unknown),
            Some(None) => None,
            Some(Some(_)) => [0, 1, 2, 3, 4, 5, 6, 7, 8, -1, -2]
                .map(|by| page.wrapping_add_signed(by * forward))
                .into_iter()
                .find(unknown),
        }
    }

    /// The whole sheet (left, top, width, height) in units of its box on screen, and its scale there.
    /// The notes and drawings on the page, `beside` which this much paper lies, are marks too.
    fn sheet(
        &self,
        page: usize,
        full: &PageBox,
        turned: u16,
        beside: impl Iterator<Item = [f64; 4]>,
    ) -> Option<([f64; 4], f64)> {
        let index = page.checked_sub(1)?;
        let crop = self.crop.flatten()?;
        if self.boxes()?.get(index)? == full {
            return None;
        }
        let least = crop.size[0].min(crop.size[1]);
        let [x, y] = crop.size.map(|size| size / least / 2.);
        let whole = ([0.5 - x, 0.5 - y, 0.5 + x, 0.5 + y], least);
        let around = self.prints[index].flatten().and_then(|[print, marks]| {
            let nearer = |a: [f64; 4], b: [f64; 4]| std::array::from_fn(|i| a[i].min(b[i]).max(0.));
            crop.around([print, beside.fold(marks, nearer)])
        });
        let (mut shown, scale) = around.map_or(whole, |shown| (shown, 1.));
        for _ in 0..turned / 90 {
            shown = [1. - shown[3], shown[0], 1. - shown[1], shown[2]];
        }
        let [left, top, right, bottom] = shown;
        let (width, height) = (right - left, bottom - top);
        let sheet = [-left / width, -top / height, 1. / width, 1. / height];
        Some((sheet, scale))
    }
}

impl Viewer {
    pub(super) fn set_hide_margins(&mut self, on: bool, cx: &mut Context<Self>) {
        self.change_margins(|viewer| viewer.margins.on = on);
        self.margins.asked_for = on;
        self.end_finding();
        cx.notify();
    }

    fn change_margins(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.shown_zoom_percent();
        self.relayout_around(self.centre(), false, change);
        self.margins.zoom_before = self.page_turn_hold.is_some().then_some(before);
    }

    /// Once the box is decided. Without one there is nothing to hide, and the reader is told.
    fn end_finding(&mut self) {
        let Some(crop) = self.margins.crop else {
            return;
        };
        if std::mem::take(&mut self.margins.asked_for) && crop.is_none() {
            self.margins.on = false;
            self.editor.feedback_key("zoom.noMargins");
        }
    }

    pub(super) fn sheet(&self, page: usize) -> Option<([f64; 4], f64)> {
        let document = self.document.as_ref()?;
        let full = document.pages.get(page.checked_sub(1)?)?;
        let notes = (document.edits.iter()).flat_map(|edits| edits.on_page(page as u32 - 1));
        let beside = notes.filter_map(|note| {
            let r = Frame::of(note, *full)?.visible();
            Some([r.left, r.top, 1. - r.left - r.width, 1. - r.top - r.height])
        });
        self.margins.sheet(page, full, self.rotation, beside)
    }

    /// Where the whole sheet of `page` lies, if its box on screen is `shown`.
    pub(super) fn sheet_rect(&self, page: usize, shown: Rect) -> Rect {
        self.sheet(page).map_or(shown, |([x, y, w, h], _)| Rect {
            left: shown.left + x * shown.width,
            top: shown.top + y * shown.height,
            width: w * shown.width,
            height: h * shown.height,
        })
    }

    /// Turns an anchor of the layout, which knows only the boxes, into a place on the page, or back.
    /// The start of a page is the start of its box.
    pub(super) fn turn_anchor(&self, mut anchor: Anchor, on_page: bool) -> Anchor {
        if anchor.affinity == Affinity::Center
            && let Some(([left, top, width, height], _)) = self.sheet(anchor.page)
        {
            let (x, y) = (&mut anchor.page_x_fraction, &mut anchor.page_y_fraction);
            (*x, *y) = match on_page {
                true => ((*x - left) / width, (*y - top) / height),
                false => (left + *x * width, (top + *y * height).clamp(0., 1.)),
            };
        }
        anchor
    }

    /// Asks for the next page to measure, once nothing is being drawn.
    pub(super) fn measure_margins(&mut self) {
        let forward = if self.scroll_dir.1 < 0 { -1 } else { 1 };
        let Some(number) = self.margins.next(self.page, forward) else {
            return;
        };
        let Some(document) = self.document.as_ref().filter(|document| {
            document.tiles.in_flight_len() == 0 && document.tiles.visible_work_done()
        }) else {
            return;
        };
        let page = document.pages[number - 1];
        let (width, height) = page.turned_size(0);
        let scale = f64::from(PICTURE_WIDTH) / width;
        let (width, height) = (PICTURE_WIDTH, (height * scale).round().max(1.) as u32);
        let id = self.tile_request_id.wrapping_add(1);
        // The reader numbers the question. No cancelled number may reach the picture in it.
        let picture = match &document.source {
            Source::Pdf(slice) => json!({"render": {
                "generation": u64::MAX, "page": number, "width": width, "height": height,
                "matrix": page_transform(page.view_box, page.user_unit, scale, page.rotation).0,
                "opaque": true, "preview": true, "slice": slice,
            }}),
            Source::Djvu(_) => json!({"djvuRender": {
                "generation": u64::MAX, "page": number, "width": width, "height": height,
                "rotation": page.rotation, "rect": [0, 0, width, height],
                "maxBytes": u64::from(width) * u64::from(height) * 4,
            }}),
        };
        if document.session.measure(id, number as u32, picture).is_ok() {
            self.tile_request_id = id;
            self.margins.asked = Some(number);
        }
    }

    /// A page was measured. One that could not be drawn is shown whole.
    pub(super) fn margins_measured(&mut self, print: Option<Print>, cx: &mut Context<Self>) {
        let Some(page) = self.margins.asked.take() else {
            return;
        };
        self.margins.prints[page - 1] = Some(print);
        let sample: Option<Vec<_>> = (self.margins.sample())
            .map(|page| self.margins.prints[page - 1])
            .collect();
        if let Some(sample) = sample.filter(|_| self.margins.crop.is_none()) {
            self.change_margins(|viewer| {
                viewer.margins.crop = Some(Crop::of(&sample));
                let pages = viewer.pages().to_vec();
                viewer.margins.fit_boxes(&pages);
            });
            self.end_finding();
        }
        cx.notify();
        self.measure_margins();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn all_print_and_the_place_in_the_text_stay_in_view(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let document = viewer.document.as_mut().unwrap();
            document.pages = vec![document.pages[0]; 40];
            viewer.margins.opened(&document.pages, false);
            let area = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(700.)));
            viewer.prepare(area, 1., false, cx);
            viewer.restore_anchor(&viewer.destination_anchor(20, 0.4, 0.5));
            viewer.set_hide_margins(true, cx);
            while let Some(page) = (viewer.margins.asked).or_else(|| viewer.margins.next(20, 1)) {
                // Left and right pages, and one with a note in its margin.
                let left = [0.1, 0.2, 0.02][if page == 25 { 2 } else { page % 2 }];
                viewer.margins.asked = Some(page);
                viewer.margins_measured(Some([[left, 0.1, 0.3 - left.max(0.1), 0.1]; 2]), cx);
                let shown = viewer.sheet(page).map_or([0., 0., 1., 1.], |sheet| sheet.0);
                assert!(shown[0] + left * shown[2] >= 0., "page {page}");
            }
            assert!(viewer.sheet(25).unwrap().1 < 1. && viewer.sheet(22).unwrap().1 == 1.);
            let placed = viewer.place(viewer.geometry.as_ref().unwrap(), 1.);
            let keys = viewer.visible_keys(&placed, false);
            assert!(!keys.is_empty());
            for key in keys {
                let page = placed.iter().find(|p| p.page == key.page as usize).unwrap();
                let [l, t, r, b] = page.part.unwrap();
                let [x, y, w, h] = key.rect.map(i64::from);
                assert!(x >= l && y >= t && x + w <= r && y + h <= b);
            }
            let edits = viewer.document.as_mut().unwrap().edits.as_mut().unwrap();
            let position = json!({"left": 0.9, "top": 0.5, "width": 0.05, "height": 0.05});
            let note = json!({"position": position, "contents": "Just written"});
            edits
                .create(crate::history::annotations::Kind::Note, 21, note)
                .unwrap();
            assert!(viewer.sheet(22).unwrap().1 < 1.);
            viewer.restore_anchor(&viewer.live_anchor());
            let geometry = viewer.geometry.clone().unwrap();
            let place =
                viewer.turn_anchor(geometry.anchor_from_scroll(viewer.scroll, (0.5, 0.5)), true);
            assert!(
                place.page == 20 && (place.page_y_fraction - 0.4).abs() < 0.02,
                "{place:?}"
            );
        });
    }

    #[gpui::test]
    fn a_book_without_wide_margins_says_so(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let document = viewer.document.as_mut().unwrap();
            document.pages = vec![document.pages[0]; 40];
            viewer.margins.opened(&document.pages, false);
            let mut press = |viewer: &mut Viewer| {
                viewer.platform(crate::shell::commands::Action::HideMargins, window, cx);
                (viewer.margins.on, viewer.margins.finding())
            };
            assert_eq!(
                [press(viewer), press(viewer)],
                [(true, true), (false, false)]
            );
            assert!(viewer.margins.next(1, 1).is_none(), "the search ends too");
            assert_eq!(press(viewer), (true, true));
            while let Some(page) = (viewer.margins.asked).or_else(|| viewer.margins.next(1, 1)) {
                viewer.margins.asked = Some(page);
                viewer.margins_measured(Some([[0.01; 4]; 2]), cx);
            }
            assert!(!viewer.margins.on && !viewer.margins.finding());
            let notice = viewer.editor.feedback_state().map(|notice| notice.key());
            assert_eq!(notice, Some("zoom.noMargins"));
        });
    }
}
