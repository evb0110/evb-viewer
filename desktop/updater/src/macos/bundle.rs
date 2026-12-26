//! App bundle facts and update ZIP extraction.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::process::run_tool;
use super::{Error, Reason};

const PLUTIL: &str = "/usr/bin/plutil";
const DITTO: &str = "/usr/bin/ditto";
const ZIPINFO: &str = "/usr/bin/zipinfo";
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Where [`extract`] puts the bundle inside the selector's scratch directory.
pub(crate) const EXTRACTED_DIR: &str = "bundle";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BundleInfo {
    pub identifier: String,
    pub version: String,
    pub executable: String,
}

/// Reads `Contents/Info.plist`, which the code signature seals.
pub(crate) fn info(bundle: &Path) -> Result<BundleInfo, Error> {
    let plist = bundle.join("Contents/Info.plist");
    let key = |name: &str| -> Result<String, Error> {
        let args = [
            OsStr::new("-extract"),
            OsStr::new(name),
            OsStr::new("raw"),
            OsStr::new("-o"),
            OsStr::new("-"),
            plist.as_os_str(),
        ];
        let output =
            run_tool(PLUTIL, &args, TOOL_TIMEOUT).map_err(|error| Error::io("plutil", error))?;
        let value = output.stdout.trim_end_matches('\n');
        if !output.status.success() || value.is_empty() || value.contains('\n') {
            return Err(Error::new(
                Reason::Invalid,
                format!("{} has no {name}", bundle.display()),
            ));
        }
        Ok(value.to_owned())
    };
    let executable = key("CFBundleExecutable")?;
    if executable.contains('/') || executable.starts_with('.') {
        return Err(Error::new(
            Reason::Invalid,
            "CFBundleExecutable is not a file name",
        ));
    }
    Ok(BundleInfo {
        identifier: key("CFBundleIdentifier")?,
        version: key("CFBundleShortVersionString")?,
        executable,
    })
}

/// A strict signature check can overlook excluded names. Also require every
/// regular file to appear in the resource seal, except the seal itself and
/// the two files covered directly by the main code signature. A directory
/// listed as nested code does not vouch for arbitrary children.
pub(super) fn unsealed_file(app: &Path, executable: &str) -> io::Result<bool> {
    let contents = app.join("Contents");
    let seal = contents.join("_CodeSignature/CodeResources");
    if !seal.symlink_metadata()?.is_file() {
        return Err(io::Error::other("missing resource seal"));
    }
    let keys = run_tool(
        PLUTIL,
        &[
            OsStr::new("-extract"),
            OsStr::new("files2"),
            OsStr::new("raw"),
            OsStr::new("-expect"),
            OsStr::new("dictionary"),
            seal.as_os_str(),
        ],
        TOOL_TIMEOUT,
    )?;
    if !keys.status.success() || keys.stdout.is_empty() {
        return Err(io::Error::other("cannot read resource seal"));
    }
    let listed: std::collections::HashSet<_> = keys.stdout.lines().map(Path::new).collect();
    let main = contents.join("MacOS").join(executable);
    let plist = contents.join("Info.plist");
    let mut pending = vec![app.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else if !kind.is_file()
                || (path != seal
                    && path != main
                    && path != plist
                    && !path
                        .strip_prefix(&contents)
                        .is_ok_and(|name| listed.contains(name)))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether the bundle holds the Electron edition. The signature seals both
/// paths, and no native package has either of them.
pub(crate) fn is_electron(bundle: &Path) -> bool {
    let kind = |path: &str| {
        bundle
            .join(path)
            .symlink_metadata()
            .map(|data| data.file_type())
    };
    kind("Contents/Resources/app.asar").is_ok_and(|kind| kind.is_file())
        && kind("Contents/Frameworks/Electron Framework.framework").is_ok_and(|kind| kind.is_dir())
}

/// Files whose first bytes are a Mach-O or universal header. Symlinks are
/// not followed; `codesign --strict` already refuses links out of the bundle.
pub(crate) fn macho_files(bundle: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![bundle.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() && is_macho(&entry.path())? {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    Ok(found)
}

fn is_macho(path: &Path) -> io::Result<bool> {
    let mut header = [0u8; 8];
    let mut file = File::open(path)?;
    let mut filled = 0;
    while filled < header.len() {
        match file.read(&mut header[filled..])? {
            0 => return Ok(false),
            read => filled += read,
        }
    }
    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    Ok(match magic {
        // MH_MAGIC, MH_MAGIC_64 and their byte-swapped forms.
        0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe => true,
        // FAT_MAGIC and FAT_MAGIC_64 share bytes with Java class files, whose
        // next word is a class file version far above any architecture count.
        0xcafe_babe | 0xcafe_babf => {
            u32::from_be_bytes([header[4], header[5], header[6], header[7]]) < 32
        }
        _ => false,
    })
}

/// Entry names may not leave the extraction directory.
pub(crate) fn is_safe_entry_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && !name.contains('\\')
        && Path::new(name)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// Extracts the update ZIP into `scratch/bundle` with `ditto`, the tool that
/// created it, so symlinks, modes and extended attributes (signatures of
/// non-Mach-O code, quarantine) survive exactly. Returns the single app
/// bundle it contains.
pub(crate) fn extract(archive: &Path, scratch: &Path) -> Result<PathBuf, Error> {
    if !scratch.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(Error::new(Reason::Invalid, "scratch is not a directory"));
    }
    let args = [OsStr::new("-1"), archive.as_os_str()];
    let listing =
        run_tool(ZIPINFO, &args, TOOL_TIMEOUT).map_err(|error| Error::io("zipinfo", error))?;
    if !listing.status.success() {
        return Err(Error::new(
            Reason::Invalid,
            format!("update archive is unreadable: {}", listing.stderr.trim()),
        ));
    }
    if let Some(name) = listing
        .stdout
        .lines()
        .find(|name| !is_safe_entry_name(name))
    {
        return Err(Error::new(
            Reason::Invalid,
            format!("update archive entry {name:?} leaves the bundle"),
        ));
    }
    let destination = scratch.join(EXTRACTED_DIR);
    match fs::remove_dir_all(&destination) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::io("clearing the extraction directory", error)),
    }
    fs::create_dir_all(&destination)
        .map_err(|error| Error::io("creating the extraction directory", error))?;
    ditto(&[
        OsStr::new("-x"),
        OsStr::new("-k"),
        archive.as_os_str(),
        destination.as_os_str(),
    ])?;
    single_app(&destination)
}

/// Copies an installed bundle with everything that belongs to it. A quarantine
/// mark stays too, so macOS judges the copy as it judged the original.
pub(super) fn copy(bundle: &Path, to: &Path) -> Result<(), Error> {
    ditto(&[bundle.as_os_str(), to.as_os_str()])
}

fn ditto(args: &[&OsStr]) -> Result<(), Error> {
    let output =
        run_tool(DITTO, args, EXTRACT_TIMEOUT).map_err(|error| Error::io("ditto", error))?;
    if output.status.success() {
        return Ok(());
    }
    let said = output.stderr.trim();
    let reason = if said.contains("No space left on device") {
        Reason::NoSpace
    } else {
        Reason::Io
    };
    Err(Error::new(
        reason,
        format!("writing the app bundle failed: {said}"),
    ))
}

/// The one `.app` directory directly inside `dir` (resource forks that
/// `ditto --sequesterRsrc` keeps in `__MACOSX` are ignored).
pub(crate) fn single_app(dir: &Path) -> Result<PathBuf, Error> {
    let mut apps = Vec::new();
    for entry in
        fs::read_dir(dir).map_err(|error| Error::io("reading the extraction directory", error))?
    {
        let entry = entry.map_err(|error| Error::io("reading the extraction directory", error))?;
        let name = entry.file_name();
        if name == "__MACOSX" {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|error| Error::io("reading the extraction directory", error))?;
        if !kind.is_dir() || Path::new(&name).extension() != Some(OsStr::new("app")) {
            return Err(Error::new(
                Reason::Invalid,
                format!("unexpected {:?} beside the app bundle", name),
            ));
        }
        apps.push(entry.path());
    }
    one_app(apps)
}

fn one_app(apps: Vec<PathBuf>) -> Result<PathBuf, Error> {
    match <[PathBuf; 1]>::try_from(apps) {
        Ok([app]) => Ok(app),
        Err(apps) => Err(Error::new(
            Reason::Invalid,
            format!("expected one app bundle, found {}", apps.len()),
        )),
    }
}

/// The one app in an open disk image. The link to Applications and the picture
/// of its window are there too.
pub(crate) fn app_in_image(mount: &Path) -> Result<PathBuf, Error> {
    let failed = |error| Error::io("reading the disk image", error);
    let mut apps = Vec::new();
    for entry in fs::read_dir(mount).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if Path::new(&entry.file_name()).extension() == Some(OsStr::new("app")) {
            apps.push(entry.path());
        }
    }
    one_app(apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_names_stay_inside() {
        for name in [
            "EVB Viewer.app/",
            "EVB Viewer.app/Contents/MacOS/EVB Viewer",
            "./a",
            "__MACOSX/._x",
        ] {
            assert!(is_safe_entry_name(name), "{name}");
        }
        for name in [
            "",
            "/etc/x",
            "../x",
            "EVB Viewer.app/../../x",
            "a\\..\\b",
            "a\0b",
        ] {
            assert!(!is_safe_entry_name(name), "{name:?}");
        }
    }

    #[test]
    fn mach_o_detection_reads_the_header() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        assert!(is_macho(&write("thin", &[0xcf, 0xfa, 0xed, 0xfe, 7, 0, 0, 1])).unwrap());
        assert!(is_macho(&write("fat", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2])).unwrap());
        assert!(!is_macho(&write("class", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52])).unwrap());
        assert!(!is_macho(&write("text", b"#!/bin/sh\n")).unwrap());
        assert!(!is_macho(&write("short", &[0xcf, 0xfa])).unwrap());
        assert!(is_macho(Path::new("/bin/sleep")).unwrap());
    }
}
