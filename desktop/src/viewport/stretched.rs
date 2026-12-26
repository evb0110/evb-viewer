//! The picture each page showed at another size, kept until the sharp one has faded in.
use super::{SHARPEN_FADE, StretchedImages};
use crate::ui::motion::ease_out;
use gpui::RenderImage;
use std::{collections::BTreeMap, sync::Arc, time::Instant};

pub(super) struct Stretched<P> {
    /// What the owner compares to tell whether the sharp picture shows the same.
    pub(super) place: P,
    pub(super) images: StretchedImages,
    pub(super) sharp: bool,
    /// Set by the first frame that is sharp.
    since: Option<Instant>,
}

pub(super) struct StretchedPictures<P> {
    pages: BTreeMap<usize, Stretched<P>>,
    /// No longer shown: the window has to release these.
    pub(super) left: StretchedImages,
}

impl<P> Default for StretchedPictures<P> {
    fn default() -> Self {
        Self {
            pages: BTreeMap::new(),
            left: Vec::new(),
        }
    }
}

impl<P> StretchedPictures<P> {
    pub(super) fn keep(&mut self, page: usize, place: P, images: StretchedImages) {
        let new = Stretched {
            place,
            images,
            sharp: false,
            since: None,
        };
        let before = self.pages.insert(page, new).map(|it| it.images);
        self.left.extend(before.into_iter().flatten());
    }

    pub(super) fn get_mut(&mut self, page: usize) -> Option<&mut Stretched<P>> {
        self.pages.get_mut(&page)
    }

    /// The pictures to paint over their sharp pages now, with opacity. A page that is no
    /// longer `shown` in its place loses its picture at once.
    pub(super) fn fade(
        &mut self,
        now: Instant,
        mut shown: impl FnMut(usize, &mut Stretched<P>) -> bool,
    ) -> Vec<(f32, StretchedImages)> {
        let mut fading = Vec::new();
        let ended = self.pages.extract_if(.., |page, it| {
            let shown = shown(*page, it);
            if !shown || !it.sharp {
                return !shown;
            }
            let elapsed = now.duration_since(*it.since.get_or_insert(now));
            if elapsed < SHARPEN_FADE {
                let opacity = 1.0 - ease_out(elapsed.div_duration_f32(SHARPEN_FADE));
                fading.push((opacity, it.images.clone()));
            }
            elapsed >= SHARPEN_FADE
        });
        self.left.extend(ended.flat_map(|(_, it)| it.images));
        fading
    }

    pub(super) fn clear(&mut self) {
        for (_, mut it) in std::mem::take(&mut self.pages) {
            self.left.append(&mut it.images);
        }
    }

    pub(super) fn has_held_images(&self) -> bool {
        !self.pages.is_empty() || !self.left.is_empty()
    }

    pub(super) fn take_all(&mut self) -> Vec<Arc<RenderImage>> {
        self.clear();
        std::mem::take(&mut self.left)
            .into_iter()
            .map(|(_, image)| image)
            .collect()
    }

    pub(super) fn holds(&self, image: &Arc<RenderImage>) -> bool {
        let mut images = self.pages.values().flat_map(|it| &it.images);
        images.any(|(_, held)| Arc::ptr_eq(held, image))
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }
}

/// One visible thumbnail row passed to [`StretchedPictures::fade_thumbnails`].
pub(super) type ThumbnailRow<'a> = (
    gpui::Bounds<gpui::Pixels>,
    &'a crate::tiles::TileKey,
    &'a Arc<RenderImage>,
    bool,
);

impl StretchedPictures<crate::tiles::TileKey> {
    /// Shared fade transition for thumbnail rails (reader Pages rail and Scan Cleanup rail):
    /// holds enlarged stand-in pictures until sharp replacements arrive, then cross-fades out.
    pub(super) fn fade_thumbnails(
        &mut self,
        rows: std::collections::HashMap<usize, ThumbnailRow<'_>>,
        now: Instant,
    ) -> Vec<(f32, StretchedImages)> {
        let fading = self.fade(now, |page, stretched| {
            let Some((bounds, key, image, enlarged)) = rows.get(&page) else {
                return false;
            };
            stretched.sharp |= !enlarged;
            stretched.images[0].0 = *bounds;
            stretched.sharp
                && stretched.place.same_picture(key)
                && !Arc::ptr_eq(&stretched.images[0].1, image)
        });
        for (page, (bounds, key, image, enlarged)) in rows {
            if enlarged && self.get_mut(page).is_none() {
                let images = vec![(bounds, Arc::clone(image))];
                self.keep(page, key.clone(), images);
            }
        }
        fading
    }
}
