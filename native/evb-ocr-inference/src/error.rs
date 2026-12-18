//! The library's error type. std only; internal modules that return `String` errors, such as `model.rs`,
//! become `Error::Model` via `From<String>`.
use std::fmt;

/// tesseroxide general error type.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// File read/write error (with path information).
    Io {
        path: String,
        source: std::io::Error,
    },
    /// PNG decoding error or unsupported PNG format.
    Png(String),
    /// traineddata / network / dictionary read error.
    Model(String),
    /// Image whose width or height is zero.
    EmptyImage { w: usize, h: usize },
    /// Scaled image narrower than the network's minimum width
    /// (Tesseract: "Image too small to scale!!" -> empty result).
    ImageTooSmall {
        w: usize,
        h: usize,
        scaled_w: usize,
        min_width: usize,
    },
    /// Image exceeding the `Options` limits (see `Options::max_scaled_width`, `max_input_pixels`).
    ImageTooLarge { w: usize, h: usize, reason: String },
    /// Invalid call parameter (e.g. pixel buffer length does not match w*h*channel).
    InvalidInput(String),
    /// Unsupported model/input combination (e.g. int8-output SoftmaxNoCTC network, input shape mismatch).
    Unsupported(String),
    /// A panic was caught while processing a line in a batch job.
    Panic(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{path}: {source}"),
            Error::Png(m) => write!(f, "PNG error: {m}"),
            Error::Model(m) => write!(f, "model error: {m}"),
            Error::EmptyImage { w, h } => write!(f, "empty image ({w}x{h})"),
            Error::ImageTooSmall {
                w,
                h,
                scaled_w,
                min_width,
            } => {
                write!(
                    f,
                    "image too small: {w}x{h} scaled width {scaled_w} < {min_width}"
                )
            }
            Error::ImageTooLarge { w, h, reason } => {
                write!(f, "image exceeds limits ({w}x{h}): {reason}")
            }
            Error::InvalidInput(m) => write!(f, "invalid input: {m}"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
            Error::Panic(m) => write!(f, "panic while processing a line: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Backward compatibility: internal modules that return `String` errors (model.rs, dict.rs, reader.rs).
impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Model(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::Model(s.to_string())
    }
}

impl Error {
    pub(crate) fn io(path: &str, source: std::io::Error) -> Self {
        Error::Io {
            path: path.to_string(),
            source,
        }
    }
}
