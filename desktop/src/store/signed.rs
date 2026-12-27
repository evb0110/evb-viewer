//! Protected signed originals: `electron/features/documents/main/signedOriginalProtection.ts`.
//!
//! A signed PDF whose open had to rewrite it (normalization, decryption) must not have its original
//! replaced: its first save is a Save As to another file. The store keeps the original's identity in
//! `signed-originals/<directory id>.json`, the record the old app reads, and refuses a plain Save and a
//! Save As to any spelling of that file: the same lookup path, the same resolved path, or the same file id.
//! A damaged original whose repaired copy may lack pages is kept by the same record; the manifest tells
//! which of the two it is.

use super::{drill, fsio, lease, reach, witness};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const DIR: &str = "signed-originals";

#[derive(Clone, Debug, PartialEq)]
pub struct Protected {
    pub raw_path: String,
    pub lookup_path: String,
    pub real_path: Option<String>,
    pub dev: Option<u64>,
    pub ino: Option<u64>,
}

fn real_path(path: &Path) -> Option<String> {
    if reach::is_known_silent(path) {
        return None;
    }
    std::fs::canonicalize(path)
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    if reach::is_known_silent(path) {
        return None;
    }
    let stat = witness::path_stat(path).ok().flatten()?;
    (stat.ino != 0).then_some((stat.dev, stat.ino))
}

/// `captureProtectedSignedOriginalIdentity`.
#[allow(
    dead_code,
    reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
)]
pub fn capture(path: &Path) -> Protected {
    let id = identity(path);
    Protected {
        raw_path: path.to_string_lossy().into_owned(),
        lookup_path: lease::lookup_key(path),
        real_path: real_path(path),
        dev: id.map(|(dev, _)| dev),
        ino: id.map(|(_, ino)| ino),
    }
}

/// `capture` for a document opened earlier, whose file may have been renamed or replaced since.
/// `baseline` is the witness of the file that was opened: its file id names that file under any name.
pub fn capture_opened(path: &Path, baseline: Option<&str>) -> Protected {
    let mut protected = capture(path);
    if let Some((dev, ino)) = baseline.and_then(witness::file_id)
        // The same id on another device is the same file after its volume was mounted again.
        && protected.ino != Some(ino)
    {
        protected.dev = Some(dev);
        protected.ino = Some(ino);
    }
    protected
}

impl Protected {
    /// Whether no file was there when the record was written.
    pub fn found_no_file(&self) -> bool {
        self.real_path.is_none() && self.dev.is_none() && self.ino.is_none()
    }
}

/// `isSameProtectedSignedOriginalPath`. The old app's record can name a folder by a link to it.
pub fn is_same(target: &Path, protected: &Protected) -> bool {
    let lookup = lease::lookup_key(target);
    if !lookup.is_empty()
        && (lookup == protected.lookup_path
            || lookup == lease::lookup_key(Path::new(&protected.raw_path)))
    {
        return true;
    }
    if let Some(target_real) = real_path(target)
        && (protected.real_path.as_deref() == Some(target_real.as_str())
            || lease::lookup_key(Path::new(&target_real)) == protected.lookup_path
            || real_path(Path::new(&protected.raw_path)).as_deref() == Some(target_real.as_str()))
    {
        return true;
    }
    let Some(target_id) = identity(target) else {
        return false;
    };
    if let (Some(dev), Some(ino)) = (protected.dev, protected.ino)
        && target_id == (dev, ino)
    {
        return true;
    }
    identity(Path::new(&protected.raw_path)) == Some(target_id)
}

fn record_path(root: &Path, id: &str) -> Option<std::path::PathBuf> {
    super::manifest::is_store_id(id).then(|| root.join(DIR).join(format!("{id}.json")))
}

fn decimal(value: &Value) -> Option<u64> {
    value.as_str()?.parse().ok()
}

pub fn read(root: &Path, id: &str) -> Option<Protected> {
    let value: Value =
        crate::bounded_json::from_slice(&std::fs::read(record_path(root, id)?).ok()?).ok()?;
    decode(&value)
}

pub(super) fn decode(value: &Value) -> Option<Protected> {
    let text = |key: &str| value.get(key)?.as_str().map(str::to_string);
    let optional = |key: &str| match value.get(key) {
        Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        _ => None,
    };
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let raw_path = text("rawPath").filter(|path| !path.is_empty())?;
    Some(Protected {
        raw_path,
        lookup_path: text("lookupPath")?,
        real_path: optional("realPath")?,
        dev: optional("dev")?.and_then(|_| decimal(&value["dev"])),
        ino: optional("ino")?.and_then(|_| decimal(&value["ino"])),
    })
}

#[allow(
    dead_code,
    reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
)]
pub fn write(root: &Path, id: &str, protected: &Protected) -> std::io::Result<()> {
    let Some(path) = record_path(root, id) else {
        return Ok(());
    };
    fsio::write_atomic(&path, &serde_json::to_vec(&encode(protected))?)
}

pub(super) fn encode(protected: &Protected) -> Value {
    json!({
        "version": 1,
        "rawPath": protected.raw_path,
        "lookupPath": protected.lookup_path,
        "realPath": protected.real_path,
        "dev": protected.dev.map(|dev| dev.to_string()),
        "ino": protected.ino.map(|ino| ino.to_string()),
    })
}

/// Tells this record from any other one the document gets.
pub fn mark(protected: &Protected) -> String {
    witness::hex(&Sha256::digest(encode(protected).to_string()))
}

pub fn clear(root: &Path, id: &str) {
    if let Some(path) = record_path(root, id) {
        let removed = drill::point("record-removal").and_then(|()| fsio::remove(&path));
        if let Err(error) = removed {
            log::warn!("An obsolete protection record stays until the next open: {error}");
        }
    }
}
