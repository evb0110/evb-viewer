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
    let fits = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .is_some_and(|(w, h)| {
            w > 0
                && h > 0
                && w <= MAX_EDGE
                && h <= MAX_EDGE
                && u64::from(w) * u64::from(h) <= MAX_PIXELS
        });
    if !fits {
        return Err(Refused::ReadFailed(name));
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
        assert_eq!(
            admit(0, 1, "wide".into(), "image/png", png(MAX_EDGE + 1, 1)),
            Err(Refused::ReadFailed("wide".into()))
        );
    }
}

// ci timing probe
