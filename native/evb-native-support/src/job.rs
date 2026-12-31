//! I/O available to a document job. Inputs are immutable snapshots. All names
//! passed to the scratch methods are relative to this job's private directory.
use std::{
    io::{self, Write},
    sync::{atomic::AtomicBool, Arc},
};

/// A host byte-access error, retained even if a reader wraps or suppresses it.
#[derive(Clone, Debug)]
pub struct StorageFailure(Arc<io::Error>);
impl std::fmt::Display for StorageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.0.as_ref(), f)
    }
}
impl std::error::Error for StorageFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

pub fn storage_error(error: io::Error) -> io::Error {
    let kind = error.kind();
    io::Error::new(kind, StorageFailure(Arc::new(error)))
}

pub fn is_io_failure(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if error.is::<StorageFailure>()
            || error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .is_some_and(|e| e.is::<StorageFailure>())
        {
            return true;
        }
        let Some(cause) = error.source() else {
            return false;
        };
        error = cause;
    }
}

/// Track the first host failure within one source operation, even if a parser
/// converts it to an envelope or recovers from it.
#[derive(Default)]
pub struct StorageFault(std::cell::RefCell<Option<StorageFailure>>);
impl StorageFault {
    pub fn read_error(&self, error: io::Error) -> io::Error {
        let kind = error.kind();
        let failure = StorageFailure(Arc::new(error));
        self.0.borrow_mut().get_or_insert_with(|| failure.clone());
        io::Error::new(kind, failure)
    }
    pub fn finish<T>(
        &self,
        result: Result<T, Box<dyn std::error::Error>>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        if let Some(failure) = self.0.borrow_mut().take() {
            return Err(io::Error::new(failure.0.kind(), failure).into());
        }
        result
    }
}

/// One direct picture can use a quarter of physical RAM, up to 3 GiB.
pub fn picture_bytes(total_mb: Option<usize>) -> usize {
    let total = total_mb.unwrap_or(crate::batch::DEFAULT_MEMORY_MB);
    total.min(12288) * (1 << 18)
}

pub trait Host {
    fn input_len(&self, index: usize) -> io::Result<u64>;
    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>>;
    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>>;
    fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
        Ok(self.scratch(name)?.map(|bytes| bytes.len() as u64))
    }
    fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let bytes = self.scratch(name)?.ok_or(io::ErrorKind::NotFound)?;
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let end = start
            .checked_add(buffer.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        let slice = bytes.get(start..end).ok_or(io::ErrorKind::UnexpectedEof)?;
        buffer.copy_from_slice(slice);
        Ok(())
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Returns Interrupted when the job is cancelled.
    fn progress(&self, completed: u32, total: u32) -> io::Result<()>;
    /// Reports progress with an optional phase name and finished 1-based page number.
    fn progress_detail(
        &self,
        completed: u32,
        total: u32,
        _phase: Option<&'static str>,
        _page: Option<u32>,
    ) -> io::Result<()> {
        self.progress(completed, total)
    }
    /// Reports where a job of several inputs is inside one of them.
    fn progress_input(
        &self,
        completed: u32,
        total: u32,
        phase: &'static str,
        at: InputProgress,
    ) -> io::Result<()> {
        self.progress_detail(completed, total, Some(phase), at.page)
    }
    fn workers(&self) -> usize;

    /// Duplicate the already open input for concurrent strip readers, when available.
    fn input_file(&self, _index: usize) -> Option<std::fs::File> {
        None
    }

    /// The flag that is set when the job is cancelled, for work that runs away
    /// from the thread of the host.
    fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }

    /// Effective memory allowance in MiB supplied by the host, when known.
    fn memory_mb(&self) -> Option<usize> {
        None
    }

    fn picture_bytes(&self) -> usize {
        picture_bytes(self.memory_mb())
    }

    fn input(&self, index: usize) -> io::Result<Vec<u8>> {
        let size = usize::try_from(self.input_len(index)?)
            .map_err(|_| io::Error::other("Input exceeds address space"))?;
        let mut data = Vec::new();
        data.try_reserve_exact(size).map_err(io::Error::other)?;
        data.resize(size, 0);
        self.read_at(index, 0, &mut data)?;
        Ok(data)
    }

    /// Publish a finished page to a subsequent run only after the write succeeds.
    fn checkpoint(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let staging = format!("{name}.part");
        {
            let mut file = self.create(&staging).map_err(storage_error)?;
            file.write_all(bytes).map_err(storage_error)?;
            file.flush().map_err(storage_error)?;
        }
        self.rename(&staging, name).map_err(storage_error)
    }
}

/// A place inside one input: its index in the job, the pages of it that are finished, and how many
/// it has when that is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputProgress {
    pub input: u32,
    pub page: Option<u32>,
    pub pages: Option<u32>,
}

/// Present one snapshot as a seekable input to streaming decoders.
pub struct Input<'a, H> {
    host: &'a H,
    index: usize,
    offset: u64,
    len: u64,
}

impl<'a, H: Host> Input<'a, H> {
    pub fn open(host: &'a H, index: usize) -> io::Result<Self> {
        Ok(Self {
            host,
            index,
            offset: 0,
            len: host.input_len(index)?,
        })
    }
}

impl<H: Host> io::Read for Input<'_, H> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self
            .len
            .saturating_sub(self.offset)
            .min(buffer.len() as u64) as usize;
        if n != 0 {
            self.host
                .read_at(self.index, self.offset, &mut buffer[..n])?;
            self.offset += n as u64;
        }
        Ok(n)
    }
}

impl<H: Host> io::Seek for Input<'_, H> {
    fn seek(&mut self, from: io::SeekFrom) -> io::Result<u64> {
        self.offset = match from {
            io::SeekFrom::Start(offset) => Some(offset),
            io::SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            io::SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

#[cfg(test)]
#[test]
fn damaged_page_data_is_no_file_failure() {
    for kind in [
        io::ErrorKind::StorageFull,
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::UnexpectedEof,
        io::ErrorKind::InvalidData,
    ] {
        assert!(!is_io_failure(&io::Error::from(kind)));
        assert!(is_io_failure(&storage_error(io::Error::from(kind))));
    }
    let fault = StorageFault::default();
    let _ = fault.read_error(io::ErrorKind::UnexpectedEof.into());
    let error = fault.finish(Ok(())).unwrap_err();
    assert!(is_io_failure(error.as_ref()));
    fault.finish(Ok(())).unwrap();
}
