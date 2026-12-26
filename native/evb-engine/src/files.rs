use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

pub(super) struct Files<'a> {
    inputs: &'a [String],
    root: PathBuf,
    disk_full: Arc<AtomicBool>,
    // Keep the active decoder's handle open without retaining every file in a book.
    current: RefCell<Option<(usize, Arc<Mutex<File>>)>>,
    // Reuse read handles for scratch/output verification so positional reads do not
    // reopen the file on every object.
    output_read: RefCell<Option<File>>,
    scratch_read: RefCell<Option<(String, File)>>,
}

fn record_disk_full(flag: &AtomicBool, error: &io::Error) {
    if matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    ) {
        flag.store(true, Ordering::Release);
    }
}

impl<'a> Files<'a> {
    #[cfg(test)]
    pub fn new(inputs: &'a [String], scratch: &str) -> Self {
        Self::with_disk_full(inputs, scratch, Arc::new(AtomicBool::new(false)))
    }

    pub fn with_disk_full(inputs: &'a [String], scratch: &str, disk_full: Arc<AtomicBool>) -> Self {
        Self {
            inputs,
            root: scratch.into(),
            disk_full,
            current: RefCell::new(None),
            output_read: RefCell::new(None),
            scratch_read: RefCell::new(None),
        }
    }

    fn track<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }

    pub fn prepare(&mut self, id: &str) -> io::Result<()> {
        self.output_read.borrow_mut().take();
        self.scratch_read.borrow_mut().take();
        self.root.push(id);
        self.track(fs::create_dir_all(&self.root))?;
        self.remove("output")
    }

    pub fn output(&self) -> Option<String> {
        self.root.join("output").is_file().then(|| {
            format!(
                "{}/output",
                self.root.file_name().unwrap_or_default().to_string_lossy()
            )
        })
    }

    fn source(&self, index: usize) -> io::Result<Arc<Mutex<File>>> {
        let mut current = self.current.borrow_mut();
        if let Some((i, file)) = current.as_ref() {
            if *i == index {
                return Ok(Arc::clone(file));
            }
        }
        let path = self.inputs.get(index).ok_or(io::ErrorKind::InvalidInput)?;
        let file = Arc::new(Mutex::new(self.track(File::open(path))?));
        current.replace((index, Arc::clone(&file)));
        Ok(file)
    }

    fn with_source<T>(
        &self,
        index: usize,
        read: impl FnOnce(&mut File) -> io::Result<T>,
    ) -> io::Result<T> {
        let file = self.source(index)?;
        let mut locked = file
            .lock()
            .map_err(|_| io::Error::other("Input reader lock poisoned"))?;
        self.track(read(&mut locked))
    }

    pub fn input_stamp(&self, index: usize) -> io::Result<evb_native_support::job::InputStamp> {
        self.with_source(index, |file| {
            let metadata = file.metadata()?;
            #[cfg(unix)]
            let identity = {
                use std::os::unix::fs::MetadataExt;
                Some((metadata.dev(), metadata.ino()))
            };
            #[cfg(not(unix))]
            let identity = None;
            Ok(evb_native_support::job::InputStamp {
                len: metadata.len(),
                modified: metadata.modified().ok(),
                created: metadata.created().ok(),
                identity,
            })
        })
    }

    pub fn worker_reader(
        &self,
        index: usize,
    ) -> io::Result<Box<dyn evb_native_support::job::ReadSeek + Send>> {
        let file = self.source(index)?;
        let len = self
            .track(
                file.lock()
                    .map_err(|_| io::Error::other("Input reader lock poisoned"))?
                    .metadata(),
            )?
            .len();
        Ok(Box::new(SnapshotReader {
            file,
            len,
            offset: 0,
            disk_full: Arc::clone(&self.disk_full),
        }))
    }

    pub fn worker_spool(
        &self,
        name: &str,
    ) -> io::Result<Box<dyn evb_native_support::job::ReadWriteSeek + Send>> {
        // A killed process may leave a private spill in scratch. Never reopen it.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = self
                .root
                .join(format!("{name}-{}-{sequence}", std::process::id()));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Box::new(WorkerSpool {
                        file: Some(file),
                        path,
                        disk_full: Arc::clone(&self.disk_full),
                    }))
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return self.track(Err(error)),
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn tile_source(&self) -> Option<(&str, std::time::SystemTime)> {
        let modified = self
            .with_source(0, |file| file.metadata()?.modified())
            .ok()?;
        Some((self.inputs.first()?, modified))
    }

    #[cfg(not(target_os = "android"))]
    pub fn tile_scan_file(&self) -> io::Result<File> {
        self.with_source(0, |file| file.try_clone())
    }

    pub fn input_len(&self, index: usize) -> io::Result<u64> {
        self.with_source(index, |file| Ok(file.metadata()?.len()))
    }

    pub fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.with_source(index, |file| {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(buffer)
        })
    }

    fn invalidate_scratch_handle(&self, name: &str) {
        if name == "output" {
            self.output_read.borrow_mut().take();
        }
        let mut scratch = self.scratch_read.borrow_mut();
        if scratch.as_ref().is_some_and(|(open, _)| open == name) {
            scratch.take();
        }
    }

    pub fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        self.invalidate_scratch_handle(name);
        Ok(Box::new(TrackedWriter {
            inner: BufWriter::new(self.track(File::create(self.root.join(name)))?),
            disk_full: Arc::clone(&self.disk_full),
        }))
    }

    pub fn append_input(&self) -> io::Result<Box<dyn Write + '_>> {
        self.invalidate_scratch_handle("output");
        let path = self.root.join("output");
        let source = self.inputs.first().ok_or(io::ErrorKind::InvalidInput)?;
        // fs::copy uses copy-on-write where available, including APFS.
        self.track(fs::copy(source, &path))?;
        // The copy also inherited the source's permissions. Save As from a
        // read-only PDF must still be able to append to its private output.
        let mut permissions = self.track(fs::metadata(&path))?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if permissions.mode() & 0o200 == 0 {
                permissions.set_mode(permissions.mode() | 0o200);
                self.track(fs::set_permissions(&path, permissions))?;
            }
        }
        #[cfg(not(unix))]
        if permissions.readonly() {
            permissions.set_readonly(false);
            self.track(fs::set_permissions(&path, permissions))?;
        }
        Ok(Box::new(TrackedWriter {
            inner: BufWriter::new(self.track(File::options().append(true).open(path))?),
            disk_full: Arc::clone(&self.disk_full),
        }))
    }

    pub fn read_output(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut cached = self.output_read.borrow_mut();
        let file = match cached.as_mut() {
            Some(file) => file,
            None => cached.insert(self.track(File::open(self.root.join("output")))?),
        };
        self.track(file.seek(SeekFrom::Start(offset)))?;
        self.track(file.read_exact(buffer))
    }

    pub fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.root.join(name)) {
            Ok(data) => Ok(Some(data)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => self.track(Err(err)),
        }
    }

    pub fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
        match fs::metadata(self.root.join(name)) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => self.track(Err(err)),
        }
    }

    pub fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut cached = self.scratch_read.borrow_mut();
        let file = match cached.as_mut() {
            Some((open, file)) if open == name => file,
            _ => {
                &mut cached
                    .insert((
                        name.to_owned(),
                        self.track(File::open(self.root.join(name)))?,
                    ))
                    .1
            }
        };
        self.track(file.seek(SeekFrom::Start(offset)))?;
        self.track(file.read_exact(buffer))
    }

    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.invalidate_scratch_handle(from);
        self.invalidate_scratch_handle(to);
        self.track(fs::rename(self.root.join(from), self.root.join(to)))
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        self.invalidate_scratch_handle(name);
        match fs::remove_file(self.root.join(name)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => self.track(result),
        }
    }
}

struct TrackedWriter<W> {
    inner: W,
    disk_full: Arc<AtomicBool>,
}

impl<W: Write> Write for TrackedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = self.inner.write(buf);
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.inner.flush();
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }
}

struct SnapshotReader {
    file: Arc<Mutex<File>>,
    len: u64,
    offset: u64,
    disk_full: Arc<AtomicBool>,
}

impl Read for SnapshotReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.len.saturating_sub(self.offset).min(bytes.len() as u64) as usize;
        if n != 0 {
            let mut file = self
                .file
                .lock()
                .map_err(|_| io::Error::other("Input reader lock poisoned"))?;
            let result = file
                .seek(SeekFrom::Start(self.offset))
                .and_then(|_| file.read_exact(&mut bytes[..n]));
            if let Err(ref error) = result {
                record_disk_full(&self.disk_full, error);
            }
            result?;
            self.offset += n as u64;
        }
        Ok(n)
    }
}

impl Seek for SnapshotReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.offset = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

struct WorkerSpool {
    file: Option<File>,
    path: PathBuf,
    disk_full: Arc<AtomicBool>,
}

impl Read for WorkerSpool {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let result = self.file.as_mut().expect("live spill").read(bytes);
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }
}

impl Write for WorkerSpool {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = self.file.as_mut().expect("live spill").write(bytes);
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.file.as_mut().expect("live spill").flush();
        if let Err(ref error) = result {
            record_disk_full(&self.disk_full, error);
        }
        result
    }
}

impl Seek for WorkerSpool {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.as_mut().expect("live spill").seek(pos)
    }
}

impl Drop for WorkerSpool {
    fn drop(&mut self) {
        // Windows cannot reliably unlink an open file.
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn combine_worker_readers_keep_independent_offsets_and_open_snapshot() {
    let root = std::env::temp_dir().join(format!("evb-combine-reader-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let source = root.join("input.tiff");
    let moved = root.join("old.tiff");
    fs::write(&source, b"abcdefgh").unwrap();
    let inputs = [source.to_string_lossy().into_owned()];
    let files = Files::new(&inputs, root.to_str().unwrap());
    let mut a = files.worker_reader(0).unwrap();
    let mut b = files.worker_reader(0).unwrap();
    let mut buf = [0u8; 2];
    a.seek(SeekFrom::Start(3)).unwrap();
    a.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"de");
    b.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ab");
    fs::rename(&source, &moved).unwrap();
    fs::write(&source, b"12345678").unwrap();
    a.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"fg");
    b.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"cd");
    drop(a);
    drop(b);
    drop(files);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn combine_worker_spill_is_seekable_and_dropped_with_its_owner() {
    let root = std::env::temp_dir().join(format!("evb-combine-spill-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let files = Files::new(&[], root.to_str().unwrap());
    let mut spill = files.worker_spool("frame-1").unwrap();
    spill.write_all(b"first second").unwrap();
    spill.flush().unwrap();
    assert_eq!(spill.seek(SeekFrom::End(0)).unwrap(), 12);
    spill.seek(SeekFrom::Start(6)).unwrap();
    let mut bytes = Vec::new();
    spill.read_to_end(&mut bytes).unwrap();
    assert_eq!(&bytes, b"second");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    drop(spill);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn edits_append_to_the_scratch_copy_of_a_read_only_source() {
    let root = std::env::temp_dir().join(format!("evb-read-only-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let source = root.join("original.pdf");
    let original = b"%PDF-1.7\n%%EOF\n";
    fs::write(&source, original).unwrap();
    let permissions = fs::metadata(&source).unwrap().permissions();
    let mut locked = permissions.clone();
    locked.set_readonly(true);
    fs::set_permissions(&source, locked).unwrap();
    let inputs = [source.to_str().unwrap().to_owned()];
    let files = Files::new(&inputs, root.to_str().unwrap());
    let appended = files.append_input().and_then(|mut file| {
        file.write_all(b"% edit\n")?;
        file.flush()
    });
    let unchanged = fs::metadata(&source).unwrap().permissions().readonly();
    fs::set_permissions(&source, permissions).unwrap();
    let output = root.join("output");
    let writable = !fs::metadata(&output).unwrap().permissions().readonly();
    let bytes = fs::read(&output).unwrap();
    let before = fs::read(&source).unwrap();
    fs::remove_dir_all(root).unwrap();
    appended.unwrap();
    assert!(unchanged && writable);
    assert_eq!(before, original);
    assert_eq!(bytes, [original.as_slice(), b"% edit\n"].concat());
}
