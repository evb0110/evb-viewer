//! I/O available to a document job. Inputs are immutable snapshots. All names
//! passed to the scratch methods are relative to this job's private directory.
use std::io::{self, Write};

pub trait Host {
    fn input_len(&self, index: usize) -> io::Result<u64>;
    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>>;
    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>>;
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Returns Interrupted when the job is cancelled.
    fn progress(&self, completed: u32, total: u32) -> io::Result<()>;
    fn workers(&self) -> usize;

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
