use evb_pdf_reader::pdf_source::ByteSource;
use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::PathBuf,
};

// Charge before the bytes reach disk, including join and overlay temporaries.
// Never refund a removed file. An early refusal just leaves conversion to the button.
struct Limited<'a> {
    writer: BufWriter<File>,
    remaining: &'a Cell<usize>,
}

impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self
            .remaining
            .get()
            .checked_sub(buf.len())
            .ok_or(io::ErrorKind::QuotaExceeded)?;
        self.remaining.set(left);
        self.writer.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

pub(super) struct Files<'a> {
    remaining: Option<Cell<usize>>,
    inputs: &'a [String],
    root: PathBuf,
    // Keep the active decoder's handle open without retaining every file in a book.
    current: RefCell<Option<(usize, File)>>,
    // Reuse read handles for scratch/output verification so positional reads do not
    // reopen the file on every object.
    output_read: RefCell<Option<File>>,
    scratch_read: RefCell<Option<(String, File)>>,
}

impl<'a> Files<'a> {
    pub fn new(inputs: &'a [String], scratch: &str) -> Self {
        Self {
            inputs,
            root: scratch.into(),
            remaining: None,
            current: RefCell::new(None),
            output_read: RefCell::new(None),
            scratch_read: RefCell::new(None),
        }
    }

    pub fn prepare(&mut self, id: &str) -> io::Result<()> {
        self.output_read.borrow_mut().take();
        self.scratch_read.borrow_mut().take();
        self.root.push(id);
        fs::create_dir_all(&self.root)?;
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

    pub(super) fn with_source<T>(
        &self,
        index: usize,
        read: impl FnOnce(&mut File) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut current = self.current.borrow_mut();
        if let Some((i, file)) = current.as_mut() {
            if *i == index {
                return read(file);
            }
        }
        let path = self.inputs.get(index).ok_or(io::ErrorKind::InvalidInput)?;
        let (_, file) = current.insert((index, File::open(path)?));
        read(file)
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
        self.with_source(index, |file| ByteSource::read_at(file, offset, buffer))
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

    pub fn limit_writes(&mut self, mut limit: usize) -> io::Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let bytes = entry?.metadata()?.len();
            limit = limit.saturating_sub(usize::try_from(bytes).unwrap_or(usize::MAX));
        }
        self.remaining = Some(Cell::new(limit));
        Ok(())
    }

    pub fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        self.invalidate_scratch_handle(name);
        let writer = BufWriter::new(File::create(self.root.join(name))?);
        match &self.remaining {
            Some(remaining) => {
                remaining.set(
                    remaining
                        .get()
                        .checked_sub(4096)
                        .ok_or(io::ErrorKind::QuotaExceeded)?,
                );
                Ok(Box::new(Limited { writer, remaining }))
            }
            None => Ok(Box::new(writer)),
        }
    }

    pub fn append_input(&self) -> io::Result<Box<dyn Write + '_>> {
        self.invalidate_scratch_handle("output");
        let path = self.root.join("output");
        let source = self.inputs.first().ok_or(io::ErrorKind::InvalidInput)?;
        if let Some(left) = &self.remaining {
            // A scan preview borrows only a share of free space, including the
            // existing PDF as well as any pictures in the appended revision.
            let mut input = File::open(source)?;
            if input.metadata()?.len() > left.get() as u64 {
                return Err(io::ErrorKind::QuotaExceeded.into());
            }
            let mut output = self.create("output")?;
            io::copy(&mut input, &mut output)?;
            return Ok(output);
        }
        // fs::copy uses copy-on-write where available, including APFS.
        fs::copy(source, &path)?;
        // The copy also inherited the source's permissions. Save As from a
        // read-only PDF must still be able to append to its private output.
        let mut permissions = fs::metadata(&path)?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if permissions.mode() & 0o200 == 0 {
                permissions.set_mode(permissions.mode() | 0o200);
                fs::set_permissions(&path, permissions)?;
            }
        }
        #[cfg(not(unix))]
        if permissions.readonly() {
            permissions.set_readonly(false);
            fs::set_permissions(&path, permissions)?;
        }
        Ok(Box::new(BufWriter::new(
            File::options().append(true).open(path)?,
        )))
    }

    pub fn read_output(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut cached = self.output_read.borrow_mut();
        let file = match cached.as_mut() {
            Some(file) => file,
            None => cached.insert(File::open(self.root.join("output"))?),
        };
        ByteSource::read_at(file, offset, buffer)
    }

    pub fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.root.join(name)) {
            Ok(data) => Ok(Some(data)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
        match fs::metadata(self.root.join(name)) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut cached = self.scratch_read.borrow_mut();
        let file = match cached.as_mut() {
            Some((open, file)) if open == name => file,
            _ => {
                &mut cached
                    .insert((name.to_owned(), File::open(self.root.join(name))?))
                    .1
            }
        };
        ByteSource::read_at(file, offset, buffer)
    }

    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.invalidate_scratch_handle(from);
        self.invalidate_scratch_handle(to);
        fs::rename(self.root.join(from), self.root.join(to))
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        self.invalidate_scratch_handle(name);
        match fs::remove_file(self.root.join(name)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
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
