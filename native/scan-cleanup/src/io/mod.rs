use evb_raster_io::DecodeLimits;
use std::{
    fmt::Write as FmtWrite,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

pub mod pbm;
pub mod png;
pub mod raster;
pub use scan_primitives::source_raster;

pub(crate) const MAX_COMPRESSED_BYTES: usize = 512 * 1024 * 1024;
const ATOMIC_TEMP_ATTEMPTS: usize = 16;
const ATOMIC_TEMP_RANDOM_BYTES: usize = 16;

pub(crate) fn decode_limits(max_pixels: u64, max_dimension: u32) -> DecodeLimits {
    DecodeLimits {
        max_pixels,
        max_dimension,
        max_compressed_bytes: MAX_COMPRESSED_BYTES,
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_atomic_with(path, |file| {
        file.write_all(bytes).map_err(|error| error.to_string())
    })
}

pub(crate) fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<(), String>,
) -> Result<(), String> {
    write_atomic_with_random(path, write, fill_publication_random)
}

/// Unpredictable bytes for publication temporary names. The browser engine
/// publishes nothing to a filesystem, so its build carries no randomness
/// source and reports any publication attempt as unavailable.
#[cfg(not(target_family = "wasm"))]
fn fill_publication_random(bytes: &mut [u8]) -> Result<(), String> {
    getrandom::fill(bytes).map_err(|error| format!("unable to obtain random bytes: {error}"))
}

#[cfg(target_family = "wasm")]
fn fill_publication_random(_bytes: &mut [u8]) -> Result<(), String> {
    Err("file publication is unavailable in the browser cleanup engine".to_owned())
}

fn randomized_temporary_path(path: &Path, random: &[u8]) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    let mut suffix = String::with_capacity(random.len() * 2);
    for byte in random {
        write!(&mut suffix, "{byte:02x}").expect("writing to a String cannot fail");
    }
    name.push(format!(".evb-tmp-{suffix}"));
    path.with_file_name(PathBuf::from(name))
}

pub(crate) fn open_randomized_temporary(
    path: &Path,
    fill_random: &mut impl FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<(File, PathBuf), String> {
    for _ in 0..ATOMIC_TEMP_ATTEMPTS {
        let mut random = [0u8; ATOMIC_TEMP_RANDOM_BYTES];
        fill_random(&mut random)?;
        let temporary = randomized_temporary_path(path, &random);
        // create_new is one atomic "does not exist + create" operation. An
        // existing symlink is therefore a collision, never something opened
        // and followed between a metadata check and this call.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((file, temporary)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(format!(
        "unable to reserve randomized publication temporary after {ATOMIC_TEMP_ATTEMPTS} attempts"
    ))
}

/// A synced copy of a destination taken while the original is still in place,
/// so a caller can record every copy durably before it removes any original.
const ATOMIC_WRITE_BUFFER_BYTES: usize = 64 * 1024;

fn write_atomic_with_random(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<(), String>,
    mut fill_random: impl FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<(), String> {
    let (file, temporary) = open_randomized_temporary(path, &mut fill_random)?;
    // Windows cannot unlink an open file. The handle closes at the end of
    // this block, before either rename or error cleanup, so the
    // no-partial-temp guarantee is cross-platform.
    let write_result = {
        let mut writer = BufWriter::with_capacity(ATOMIC_WRITE_BUFFER_BYTES, file);
        write(&mut writer).and_then(|()| {
            let file = writer
                .into_inner()
                .map_err(|error| error.into_error().to_string())?;
            file.sync_all().map_err(|error| error.to_string())
        })
    };
    let result =
        write_result.and_then(|()| fs::rename(&temporary, path).map_err(|error| error.to_string()));
    // A successful rename consumed the temporary; every other exit removes
    // the partial file. Never leave an attacker-predictable reusable path.
    let _ = fs::remove_file(&temporary);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        sync::atomic::{AtomicU64, Ordering},
    };

    static TEST_DIRECTORY_ID: AtomicU64 = AtomicU64::new(0);

    fn test_directory(label: &str) -> PathBuf {
        let id = TEST_DIRECTORY_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-atomic-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn atomic_publication_retries_a_preexisting_random_temporary() {
        let directory = test_directory("collision");
        let output = directory.join("page.png");
        let collision = randomized_temporary_path(&output, &[0; ATOMIC_TEMP_RANDOM_BYTES]);
        fs::write(&collision, b"preexisting").unwrap();
        let fills = Cell::new(0usize);

        write_atomic_with_random(
            &output,
            |file| {
                file.write_all(b"published")
                    .map_err(|error| error.to_string())
            },
            |bytes| {
                let value = u8::from(fills.get() > 0);
                fills.set(fills.get() + 1);
                bytes.fill(value);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(fs::read(&output).unwrap(), b"published");
        assert_eq!(fs::read(&collision).unwrap(), b"preexisting");
        assert_eq!(fills.get(), 2);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_publication_bounds_repeated_collisions_without_touching_them() {
        let directory = test_directory("bounded-collision");
        let output = directory.join("page.png");
        let collision = randomized_temporary_path(&output, &[0; ATOMIC_TEMP_RANDOM_BYTES]);
        fs::write(&collision, b"preexisting").unwrap();
        let wrote = Cell::new(false);

        let error = write_atomic_with_random(
            &output,
            |_| {
                wrote.set(true);
                Ok(())
            },
            |bytes| {
                bytes.fill(0);
                Ok(())
            },
        )
        .unwrap_err();

        assert!(error.contains("after 16 attempts"));
        assert!(!wrote.get());
        assert_eq!(fs::read(&collision).unwrap(), b"preexisting");
        assert!(!output.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn atomic_publication_never_follows_a_temporary_symlink() {
        use std::os::unix::fs::symlink;

        let directory = test_directory("symlink");
        let output = directory.join("page.png");
        let victim = directory.join("victim");
        fs::write(&victim, b"victim").unwrap();
        let collision = randomized_temporary_path(&output, &[0; ATOMIC_TEMP_RANDOM_BYTES]);
        symlink(&victim, &collision).unwrap();
        let fills = Cell::new(0usize);

        write_atomic_with_random(
            &output,
            |file| {
                file.write_all(b"published")
                    .map_err(|error| error.to_string())
            },
            |bytes| {
                bytes.fill(u8::from(fills.get() > 0));
                fills.set(fills.get() + 1);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(fs::read(&victim).unwrap(), b"victim");
        assert_eq!(fs::read(&output).unwrap(), b"published");
        assert!(fs::symlink_metadata(&collision)
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_publication_removes_partial_files_after_write_and_rename_errors() {
        let directory = test_directory("cleanup");
        let output = directory.join("page.png");
        let random = [7u8; ATOMIC_TEMP_RANDOM_BYTES];
        let temporary = randomized_temporary_path(&output, &random);
        let error = write_atomic_with_random(
            &output,
            |file| {
                file.write_all(b"partial").unwrap();
                Err("forced write failure".into())
            },
            |bytes| {
                bytes.copy_from_slice(&random);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error, "forced write failure");
        assert!(!temporary.exists());
        assert!(!output.exists());

        fs::create_dir(&output).unwrap();
        fs::write(output.join("child"), b"occupied").unwrap();
        let error = write_atomic_with_random(
            &output,
            |file| {
                file.write_all(b"partial")
                    .map_err(|error| error.to_string())
            },
            |bytes| {
                bytes.copy_from_slice(&random);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(!error.is_empty());
        assert!(!temporary.exists());
        assert!(output.join("child").exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
