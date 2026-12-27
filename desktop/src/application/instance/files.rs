//! The socket and the update handoff accept older file URL lists. New peers
//! exchange the original OS strings, including unpaired UTF-16 code units.
use super::*;
use serde::Deserialize;
use std::ffi::OsString;

#[derive(Deserialize)]
#[serde(untagged)]
enum Files {
    Urls(Vec<String>),
    Native(Vec<OsString>),
}

pub(in crate::application) fn serialize<S: serde::Serializer>(
    paths: &[PathBuf],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(paths.iter().map(|p| p.as_os_str()))
}

pub(in crate::application) fn deserialize<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<PathBuf>, D::Error> {
    let invalid = || serde::de::Error::custom("invalid activation path");
    let paths: Vec<PathBuf> = match Files::deserialize(deserializer)? {
        Files::Urls(urls) => urls
            .iter()
            .map(|url| legacy(url).ok_or_else(invalid))
            .collect::<Result<_, _>>()?,
        Files::Native(names) => names.into_iter().map(PathBuf::from).collect(),
    };
    paths
        .iter()
        .all(|p| p.is_absolute() && !p.as_os_str().as_encoded_bytes().contains(&0))
        .then_some(paths)
        .ok_or_else(invalid)
}

pub(super) fn for_old_owner(paths: &[PathBuf], combine: bool) -> io::Result<Vec<u8>> {
    let urls = paths
        .iter()
        .map(|path| {
            let url =
                url::Url::from_file_path(path).map_err(|_| fsio::invalid("not a file URL"))?;
            // Old owners open an empty name on conversion failure.
            super::super::file_url(url.as_str())
                .ok_or_else(|| fsio::invalid("unsupported file URL"))?;
            Ok(String::from(url))
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(if combine {
        serde_json::to_vec(&serde_json::json!({"combine": urls}))?
    } else {
        serde_json::to_vec(&urls)?
    })
}

fn legacy(value: &str) -> Option<PathBuf> {
    // Only the old internal encoder used this authority to mean a UNC host.
    // The URL standard drops it. Decode the segments with a non-special host.
    #[cfg(windows)]
    if let Some(rest) = value.strip_prefix("file://localhost/") {
        let path = super::super::file_url(&format!("file://server/{rest}"))?;
        let unc = PathBuf::from(format!(
            r"\\localhost\{}",
            path.to_str()?.strip_prefix(r"\\server\")?
        ));
        return (url::Url::from_file_path(&unc).ok()?.as_str() == value).then_some(unc);
    }
    super::super::file_url(value)
}
