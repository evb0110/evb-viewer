//! Composer image attachments (section 12.1, panel row), with Electron's
//! limits: at most eight images per message, each an `image/*` of at most
//! 10 MB whose header decodes within 8,192 pixels a side and 20 megapixels
//! (`assistantImageAttachments.ts`, `ASSISTANT_IMAGE_RESOURCE_LIMITS`). An
//! image is pasted, as in Electron, and removed before sending with its
//! own button. Each driver receives it in its documented form: a data URL
//! for Codex, a base64 content block for Claude and an `images` entry for Pi.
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

/// Checks one image in Electron's order: type, size, count, then its header.
pub fn admit(
    existing: usize,
    id: u64,
    name: String,
    mime: &str,
    bytes: Vec<u8>,
) -> Result<Attachment, Refused> {
    let mime = mime.trim().to_ascii_lowercase();
    if !mime.starts_with("image/") {
        return Err(Refused::Unsupported(name));
    }
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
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
    Ok(Attachment {
        id,
        name: name.trim().chars().take(160).collect(),
        mime,
        bytes: Arc::new(bytes),
    })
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
}
