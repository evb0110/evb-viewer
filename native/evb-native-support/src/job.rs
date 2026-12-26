//! I/O available to a document job. Inputs are immutable snapshots. All names
//! passed to the scratch methods are relative to this job's private directory.
use std::io::{self, Read, Seek, Write};
use std::sync::{atomic::AtomicBool, Arc};

/// An independently positioned immutable job input, owned by one worker.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// One private, seekable encoded-page spill. Dropping it releases its storage.
pub trait ReadWriteSeek: Read + Write + Seek {}
impl<T: Read + Write + Seek> ReadWriteSeek for T {}

/// Native source metadata recorded while the immutable job input is open.
/// Hosts whose inputs are intrinsically immutable (e.g. browser Blobs) may omit it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputStamp {
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
    pub created: Option<std::time::SystemTime>,
    pub identity: Option<(u64, u64)>,
}

pub trait Host {
    fn input_stamp(&self, _index: usize) -> io::Result<Option<InputStamp>> {
        Ok(None)
    }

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

    /// Optional worker-owned reader. Hosts without this capability stay serial.
    fn worker_reader(&self, _index: usize) -> io::Result<Option<Box<dyn ReadSeek + Send>>> {
        Ok(None)
    }

    /// Optional private disk-backed page spill. No host object moves to a worker.
    fn worker_spool(&self, _name: &str) -> io::Result<Option<Box<dyn ReadWriteSeek + Send>>> {
        Ok(None)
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
            let mut file = self.create(&staging)?;
            file.write_all(bytes)?;
            file.flush()?;
        }
        self.rename(&staging, name)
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
