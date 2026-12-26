//! The one way to ask for existing files. Each request lists only what its command takes, so a
//! file is never offered first and refused after.
use super::settings::Settings;
use crate::pilot_edit::{self, combine};
use evb_pointer::picker::FileTypes;
use futures::channel::oneshot::Receiver;
use gpui::{App, PathPromptOptions};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Files {
    /// Documents for tabs. Pictures open as a new PDF.
    Open,
    InsertPages {
        before: bool,
    },
    Combine,
    /// One picture to place on a page.
    Image,
}

impl Files {
    /// Title, filter name, button and file name endings.
    fn request(
        self,
    ) -> (
        &'static str,
        &'static str,
        Option<&'static str>,
        &'static [&'static str],
    ) {
        let documents = "dialogs.documentsFilter";
        match self {
            Self::Open => (
                "dialogs.openDocument",
                documents,
                Some("toolbar.openPdf"),
                &combine::COMBINABLE,
            ),
            Self::InsertPages { before } => (
                "dialogs.insertPagesFromPdf",
                documents,
                Some(if before {
                    "pageOps.insertBefore"
                } else {
                    "pageOps.insertAfter"
                }),
                &combine::COMBINABLE,
            ),
            Self::Combine => (
                "dialogs.combineFiles",
                documents,
                Some("combinePdf.chooseFiles"),
                &combine::COMBINABLE,
            ),
            Self::Image => (
                "dialogs.openImage",
                "dialogs.imagesFilter",
                None,
                &pilot_edit::IMAGE_EXTENSIONS,
            ),
        }
    }

    pub fn pick(self, cx: &App) -> Receiver<gpui::Result<Option<Vec<PathBuf>>>> {
        let strings = &cx.global::<Settings>().active.strings;
        let (title, name, button, extensions) = self.request();
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: self != Self::Image,
            prompt: button.map(|key| strings.text(key).to_owned().into()),
        };
        FileTypes {
            title: strings.text(title).to_owned(),
            name: strings.text(name).to_owned(),
            extensions: extensions.to_vec(),
        }
        .offer(|| cx.prompt_for_paths(options))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::Strings;

    #[test]
    fn a_picker_lists_only_what_its_command_takes() {
        let strings = Strings::default();
        for files in [
            Files::Open,
            Files::InsertPages { before: true },
            Files::InsertPages { before: false },
            Files::Combine,
            Files::Image,
        ] {
            let (title, name, button, extensions) = files.request();
            for key in [Some(title), Some(name), button].into_iter().flatten() {
                assert_ne!(strings.text(key), key, "{files:?} has no text for {key}");
            }
            for extension in extensions {
                let taken = if files == Files::Image {
                    if *extension == "apng" {
                        // APNG carries the PNG magic signature (not registered in `ImageFormat::from_extension`);
                        // verify through the real `read_image` path.
                        let mut animated = Vec::new();
                        let mut encoder = png::Encoder::new(&mut animated, 2, 2);
                        encoder.set_color(png::ColorType::Rgb);
                        encoder.set_depth(png::BitDepth::Eight);
                        encoder.set_animated(2, 0).unwrap();
                        let mut writer = encoder.write_header().unwrap();
                        writer.write_image_data(&[255; 12]).unwrap();
                        writer.write_image_data(&[0; 12]).unwrap();
                        writer.finish().unwrap();
                        let dir = tempfile::tempdir().unwrap();
                        let path = dir.path().join("sample.apng");
                        std::fs::write(&path, &animated).unwrap();
                        pilot_edit::read_image(&path).is_ok()
                    } else {
                        matches!(*extension, "svg" | "svgz")
                            || image::ImageFormat::from_extension(extension)
                                .is_some_and(pilot_edit::places_image)
                    }
                } else {
                    combine::combinable(format!("a.{extension}").as_ref())
                };
                assert!(taken, "{files:?} lists {extension} and refuses it");
            }
        }
        assert!(Files::Image.request().3.contains(&"apng"));
    }
}
