//! Composer image attachments (section 12.1, panel row), with Electron's
//! limits: at most eight images per message, each an `image/*` of at most
//! 10 MB whose header decodes within 8,192 pixels a side and 20 megapixels
//! (`assistantImageAttachments.ts`, `ASSISTANT_IMAGE_RESOURCE_LIMITS`). An
//! image is pasted, as in Electron, and removed before sending with its
//! own button. Each driver receives it in its documented form: a data URL
//! for Codex, a base64 content block for Claude and an `images` entry for Pi.
//! The clipboards of Windows, macOS and X11 can hand over an uncompressed BMP
//! or TIFF; Chromium gave Electron a PNG, and so does `admit`.
use base64::Engine;
use std::sync::Arc;

pub const MAX_IMAGES: usize = 8;
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
pub const SIZE_LABEL: &str = "10 MB";
const MAX_EDGE: u32 = 8_192;
const MAX_PIXELS: u64 = 20_000_000;
const MAX_MEGAPIXELS: u64 = MAX_PIXELS / 1_000_000;
/// `ASSISTANT_IMAGE_ONLY_PROMPT`, sent when a message has only images.
pub const IMAGE_ONLY_PROMPT: &str = "Please answer using the attached image.";

#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub id: u64,
    pub name: String,
    pub mime: String,
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    Unsupported(String),
    TooLarge(String),
    DimensionsTooLarge {
        name: String,
        width: u32,
        height: u32,
    },
    Limit,
    ReadFailed(String),
}

impl Refused {
    /// The composer's message, in the reader's language.
    pub fn render(&self, strings: &crate::shell::catalog::Strings) -> String {
        match self {
            Self::Unsupported(name) => strings
                .text("assistant.imageUnsupported")
                .replace("{name}", name),
            Self::TooLarge(name) => strings
                .text("assistant.imageTooLarge")
                .replace("{name}", name)
                .replace("{size}", SIZE_LABEL),
            Self::DimensionsTooLarge {
                name,
                width,
                height,
            } => strings
                .text("assistant.imageDimensionsTooLarge")
                .replace("{name}", name)
                .replace("{width}", &width.to_string())
                .replace("{height}", &height.to_string())
                .replace("{maxPixels}", &MAX_MEGAPIXELS.to_string())
                .replace("{maxEdge}", &MAX_EDGE.to_string()),
            Self::Limit => strings
                .text("assistant.imageAttachmentLimit")
                .replace("{count}", &MAX_IMAGES.to_string()),
            Self::ReadFailed(name) => strings
                .text("assistant.imageReadFailed")
                .replace("{name}", name),
        }
    }
}

/// The types every provider takes as they are.
const SENT_AS_IS: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Checks one image in Electron's order: type, size, count, then its header.
/// The size limit holds for the bytes that are sent, so an image of another
/// type is turned into a PNG first, once its header is within the limits.
pub fn admit(
    existing: usize,
    id: u64,
    name: String,
    mime: &str,
    bytes: Vec<u8>,
) -> Result<Attachment, Refused> {
    let mut mime = mime.trim().to_ascii_lowercase();
    let mut bytes = bytes;
    let convert = !SENT_AS_IS.contains(&mime.as_str());
    if !mime.starts_with("image/") {
        return Err(Refused::Unsupported(name));
    }
    if bytes.is_empty() || (!convert && bytes.len() > MAX_BYTES) {
        return Err(Refused::TooLarge(name));
    }
    if existing >= MAX_IMAGES {
        return Err(Refused::Limit);
    }
    let Some((w, h)) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .filter(|&(w, h)| w > 0 && h > 0)
    else {
        return Err(Refused::ReadFailed(name));
    };
    if w > MAX_EDGE || h > MAX_EDGE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(Refused::DimensionsTooLarge {
            name,
            width: w,
            height: h,
        });
    }
    if convert {
        let Some(png) = to_png(&bytes) else {
            return Err(Refused::ReadFailed(name));
        };
        if png.len() > MAX_BYTES {
            return Err(Refused::TooLarge(name));
        }
        mime = "image/png".into();
        bytes = png;
    }
    Ok(Attachment {
        id,
        name: name.trim().chars().take(160).collect(),
        mime,
        bytes: Arc::new(bytes),
    })
}

fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let decoded: image::DynamicImage = if decoded.color().has_alpha() {
        decoded.into_rgba8().into()
    } else {
        decoded.into_rgb8().into()
    };
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

impl Attachment {
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.bytes.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbImage::new(w, h)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn limits_match_electron() {
        let ok = admit(0, 1, "a.png".into(), "image/PNG", png(4, 3)).unwrap();
        assert_eq!(ok.mime, "image/png");
        assert!(ok.base64().starts_with("iVBOR"));
        assert_eq!(
            admit(0, 1, "n.txt".into(), "text/plain", b"x".to_vec()),
            Err(Refused::Unsupported("n.txt".into()))
        );
        assert_eq!(
            admit(0, 1, "e".into(), "image/png", Vec::new()),
            Err(Refused::TooLarge("e".into()))
        );
        assert_eq!(
            admit(0, 1, "big".into(), "image/png", vec![0; MAX_BYTES + 1]),
            Err(Refused::TooLarge("big".into()))
        );
        assert_eq!(
            admit(MAX_IMAGES, 1, "9th".into(), "image/png", png(2, 2)),
            Err(Refused::Limit)
        );
        assert_eq!(
            admit(0, 1, "bad".into(), "image/png", b"not a png".to_vec()),
            Err(Refused::ReadFailed("bad".into()))
        );
        let wide_err =
            admit(0, 1, "wide.png".into(), "image/png", png(MAX_EDGE + 1, 1)).unwrap_err();
        assert_eq!(
            wide_err,
            Refused::DimensionsTooLarge {
                name: "wide.png".into(),
                width: MAX_EDGE + 1,
                height: 1,
            }
        );

        // Real PNG declaring 5000x4001 (20.005 MP > 20 MP, <= 8192 edge, ~30 KB compressed).
        let mut big_mp = Vec::new();
        image::GrayImage::new(5000, 4001)
            .write_to(
                &mut std::io::Cursor::new(&mut big_mp),
                image::ImageFormat::Png,
            )
            .unwrap();
        let mp_err = admit(0, 1, "photo.png".into(), "image/png", big_mp).unwrap_err();
        assert_eq!(
            mp_err,
            Refused::DimensionsTooLarge {
                name: "photo.png".into(),
                width: 5000,
                height: 4001,
            }
        );
        let en = crate::shell::catalog::Strings::new(crate::shell::catalog::language("en"));
        let msg = mp_err.render(&en);
        assert!(msg.contains("photo.png"));
        assert!(msg.contains("5000×4001"));
        assert!(msg.contains("20 MP"));
        assert!(msg.contains("8192 px"));
        assert!(!msg.contains("Could not read"));
    }

    #[test]
    fn a_pasted_bitmap_is_sent_as_png() {
        let encoded = |image: image::DynamicImage, format| {
            let mut out = Vec::new();
            image
                .write_to(&mut std::io::Cursor::new(&mut out), format)
                .unwrap();
            out
        };
        // Print Screen on a 2560x1440 screen: over 10 MB until it is compressed.
        let screen = image::RgbaImage::from_fn(2560, 1440, |x, y| {
            image::Rgba([(x / 16) as u8, (y / 16) as u8, 40, 255])
        });
        let bmp = encoded(screen.clone().into(), image::ImageFormat::Bmp);
        assert!(bmp.len() > MAX_BYTES);
        let sent = admit(0, 1, "Image 1".into(), "image/bmp", bmp).unwrap();
        assert_eq!(sent.mime, "image/png");
        assert!(sent.bytes.len() <= MAX_BYTES);
        let read = image::load_from_memory_with_format(&sent.bytes, image::ImageFormat::Png);
        assert_eq!(read.unwrap().into_rgba8(), screen);

        let small = image::RgbImage::from_pixel(3, 2, image::Rgb([200, 10, 30]));
        let tiff = encoded(small.into(), image::ImageFormat::Tiff);
        let sent = admit(0, 2, "Image 2".into(), "image/tiff", tiff).unwrap();
        assert_eq!(sent.mime, "image/png");

        // Only the header is there: the limit is applied before any decoding.
        let mut huge = encoded(
            image::GrayImage::new(5000, 4001).into(),
            image::ImageFormat::Bmp,
        );
        huge.truncate(2_000);
        assert_eq!(
            admit(0, 3, "Image 3".into(), "image/bmp", huge),
            Err(Refused::DimensionsTooLarge {
                name: "Image 3".into(),
                width: 5000,
                height: 4001,
            })
        );
    }
}
