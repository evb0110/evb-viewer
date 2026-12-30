//! The attributes a reader gives a file, such as tags and comments, which a Save must keep although it
//! puts a new file in place. Only names the reader owns are kept. Security marks (`security.*`,
//! `system.*`, `trusted.*`, `com.apple.quarantine`, `Zone.Identifier`) say where bytes came from or who may
//! use them: a new file never gets them from the one it replaces. Who may open the file is kept apart from
//! these, by `access`.
//!
//! Windows keeps nothing. Explorer stores no tags or comments for a PDF outside its bytes, and the one
//! common alternate stream is `Zone.Identifier`. `ReplaceFileW` would carry that along, and cannot keep a
//! displaced file another program changed meanwhile the way the store does.

use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_owned_by_reader(name: &[u8]) -> bool {
    #[cfg(target_os = "macos")]
    return matches!(
        name,
        b"com.apple.metadata:_kMDItemUserTags"
            | b"com.apple.metadata:kMDItemFinderComment"
            // The label colour, and the custom icon with its flag.
            | b"com.apple.FinderInfo"
            | b"com.apple.ResourceFork"
    );
    #[cfg(target_os = "linux")]
    {
        // Samba keeps Windows streams, the mark of the web among them, under `user.` names.
        let lower = name.to_ascii_lowercase();
        let contains = |mark: &[u8]| lower.windows(mark.len()).any(|part| part == mark);
        name.starts_with(b"user.") && !contains(b"zone.identifier") && !contains(b"quarantine")
    }
}

/// The reader's attributes of a file, by name; without a value where one is there but cannot be read.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default, PartialEq)]
pub struct Attributes(std::collections::BTreeMap<std::ffi::CString, Option<Vec<u8>>>);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Attributes {
    fn read(file: &std::fs::File) -> std::io::Result<Self> {
        #[cfg(target_os = "macos")]
        const GONE: i32 = libc::ENOATTR;
        #[cfg(target_os = "linux")]
        const GONE: i32 = libc::ENODATA;
        super::drill::point("attribute-list")?;
        let mut found = Self::default();
        for name in sys::list(file)? {
            if !is_owned_by_reader(name.to_bytes()) {
                continue;
            }
            let value = super::drill::point("attribute-read").and_then(|()| sys::get(file, &name));
            match value {
                Ok(value) => drop(found.0.insert(name, Some(value))),
                Err(error) if error.raw_os_error() == Some(GONE) => {}
                Err(error) => {
                    report(Err(error));
                    found.0.insert(name, None);
                }
            }
        }
        Ok(found)
    }

    /// Makes on `file` the changes that lead from these attributes to `wanted`. One the volume refuses does
    /// not cost the others, and one of unknown value stays as `file` has it.
    fn change(&self, wanted: &Self, file: &std::fs::File) -> std::io::Result<()> {
        let mut result = Ok(());
        for name in self.0.keys().filter(|name| !wanted.0.contains_key(*name)) {
            result = sys::remove(file, name).and(result);
        }
        for (name, value) in &wanted.0 {
            if let Some(known) = value
                && self.0.get(name) != Some(value)
            {
                result = sys::set(file, name, known).and(result);
            }
        }
        result
    }
}

/// Gives the new file at `to` the mark that says `from`, which it came out of, is from the internet. The
/// system then warns before it opens a program. Best effort, as not every volume holds marks.
pub fn carry_origin(from: &Path, to: &Path) {
    #[cfg(target_os = "macos")]
    let result = (|| {
        let name = c"com.apple.quarantine";
        match sys::get(&std::fs::File::open(from)?, name) {
            Ok(mark) => sys::set(&std::fs::File::open(to)?, name, &unapproved(mark)),
            Err(error) if error.raw_os_error() == Some(libc::ENOATTR) => Ok(()),
            Err(error) => Err(error),
        }
    })();
    #[cfg(windows)]
    let result = {
        let stream = |path: &Path| {
            let mut name = path.as_os_str().to_owned();
            name.push(":Zone.Identifier");
            name
        };
        match std::fs::read(stream(from)) {
            Ok(mark) => std::fs::write(stream(to), mark),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let result = {
        let _ = (from, to);
        std::io::Result::Ok(())
    };
    if let Err(error) = result {
        log::warn!("Cannot mark a saved file as one from the internet: {error}");
    }
}

/// The reader's consent to open the PDF (0x40 in the flags, which come first) is none for what is in it.
#[cfg(target_os = "macos")]
fn unapproved(mut mark: Vec<u8>) -> Vec<u8> {
    let flags = mark
        .get(..4)
        .and_then(|flags| std::str::from_utf8(flags).ok());
    if let Some(flags) = flags.and_then(|flags| u16::from_str_radix(flags, 16).ok()) {
        mark[..4].copy_from_slice(format!("{:04x}", flags & !0x40).as_bytes());
    }
    mark
}

/// Gives the staged file at `temp` the reader's attributes of the file at `destination`, and no other
/// ones: a copy of an earlier revision can carry tags the reader has removed since. Best effort, as a
/// volume without attributes must not fail the Save. Answers what it read, for `follow` to complete.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn keep(destination: &Path, temp: &Path) -> Attributes {
    let read = (|| {
        let temp = std::fs::File::open(temp)?;
        let wanted = Attributes::read(&std::fs::File::open(destination)?)?;
        report(Attributes::read(&temp)?.change(&wanted, &temp));
        Ok(wanted)
    })();
    read.unwrap_or_else(|error| {
        report(Err(error));
        Attributes::default()
    })
}

/// Repeats on the saved file at `destination` what the reader changed on the `displaced` one after `keep`
/// had read its attributes. Answers whether there was anything to repeat.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn follow(kept: &Attributes, displaced: &Path, destination: &Path) -> bool {
    let now = std::fs::File::open(displaced).and_then(|file| Attributes::read(&file));
    match now {
        Ok(now) if now == *kept => false,
        Ok(now) => {
            report(std::fs::File::open(destination).and_then(|file| kept.change(&now, &file)));
            true
        }
        Err(error) => {
            report(Err(error));
            false
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn report(result: std::io::Result<()>) {
    if let Err(error) = result {
        log::warn!("Cannot keep every attribute of the saved file: {error}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub struct Attributes;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn keep(_destination: &Path, _temp: &Path) -> Attributes {
    Attributes
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn follow(_kept: &Attributes, _displaced: &Path, _destination: &Path) -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod sys {
    use std::ffi::{CStr, CString};
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    /// Asks for the size, then reads; again when the value grew in between.
    fn sized(call: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
        loop {
            let size = call(std::ptr::null_mut(), 0);
            let size = usize::try_from(size).map_err(|_| io::Error::last_os_error())?;
            let mut bytes = vec![0; size];
            if size == 0 {
                return Ok(bytes);
            }
            match usize::try_from(call(bytes.as_mut_ptr(), size)) {
                Ok(read) => {
                    bytes.truncate(read);
                    return Ok(bytes);
                }
                Err(_) => {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ERANGE) {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub fn list(file: &File) -> io::Result<Vec<CString>> {
        let fd = file.as_raw_fd();
        let names = sized(|buffer, size| {
            // SAFETY: the descriptor is open, and the buffer holds `size` bytes or is null for a query.
            unsafe {
                #[cfg(target_os = "macos")]
                return libc::flistxattr(fd, buffer.cast(), size, 0);
                #[cfg(target_os = "linux")]
                return libc::flistxattr(fd, buffer.cast(), size);
            }
        })?;
        Ok(names
            .split_inclusive(|byte| *byte == 0)
            .filter_map(|name| CStr::from_bytes_with_nul(name).ok())
            .map(CStr::to_owned)
            .collect())
    }

    pub fn get(file: &File, name: &CStr) -> io::Result<Vec<u8>> {
        let fd = file.as_raw_fd();
        sized(|buffer, size| {
            // SAFETY: as in `list`; the name is NUL-terminated.
            unsafe {
                #[cfg(target_os = "macos")]
                return libc::fgetxattr(fd, name.as_ptr(), buffer.cast(), size, 0, 0);
                #[cfg(target_os = "linux")]
                return libc::fgetxattr(fd, name.as_ptr(), buffer.cast(), size);
            }
        })
    }

    pub fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
        let (fd, bytes, size) = (file.as_raw_fd(), value.as_ptr().cast(), value.len());
        // SAFETY: the descriptor is open, the name NUL-terminated, and the value holds `size` bytes.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            let result = libc::fsetxattr(fd, name.as_ptr(), bytes, size, 0, 0);
            #[cfg(target_os = "linux")]
            let result = libc::fsetxattr(fd, name.as_ptr(), bytes, size, 0);
            result
        };
        answer(result)
    }

    pub fn remove(file: &File, name: &CStr) -> io::Result<()> {
        let fd = file.as_raw_fd();
        // SAFETY: the descriptor is open and the name NUL-terminated.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            let result = libc::fremovexattr(fd, name.as_ptr(), 0);
            #[cfg(target_os = "linux")]
            let result = libc::fremovexattr(fd, name.as_ptr());
            result
        };
        answer(result)
    }

    fn answer(result: i32) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}
