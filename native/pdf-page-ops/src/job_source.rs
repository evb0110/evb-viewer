use evb_native_support::job::Host;
use evb_pdf_reader::pdf_source::ByteSource;
use std::io::{self, Write};

/// Positional access to one immutable input without materializing the whole PDF.
pub fn job_source(host: &impl Host, index: usize) -> impl ByteSource + '_ {
    Source { host, index }
}

/// Positional access to a private scratch file without buffering it in memory.
pub fn scratch_source<'a, H: Host>(host: &'a H, name: &'a str) -> impl ByteSource + 'a {
    ScratchSource { host, name }
}

/// Presents `base` (`0..base_len`) followed by `tail` (`0..tail_len`) without copying either.
#[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
pub(crate) struct ChainedSource<A, B> {
    pub(crate) base: A,
    pub(crate) base_len: u64,
    pub(crate) tail: B,
    pub(crate) tail_len: u64,
}

#[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
impl<A: ByteSource, B: ByteSource> ByteSource for ChainedSource<A, B> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if buffer.is_empty() {
            return Ok(());
        }
        let total = self
            .base_len
            .checked_add(self.tail_len)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if end > total {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if end <= self.base_len {
            return self.base.read_at(offset, buffer);
        }
        if offset >= self.base_len {
            return self.tail.read_at(offset - self.base_len, buffer);
        }
        let first_len =
            usize::try_from(self.base_len - offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        self.base.read_at(offset, &mut buffer[..first_len])?;
        self.tail.read_at(0, &mut buffer[first_len..])
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        if len == 0 {
            return Ok(());
        }
        let total = self
            .base_len
            .checked_add(self.tail_len)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if offset.checked_add(len).is_none_or(|end| end > total) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if offset < self.base_len {
            let take = len.min(self.base_len - offset);
            self.base.copy_range(offset, take, output)?;
            offset += take;
            len -= take;
        }
        if len > 0 {
            self.tail.copy_range(offset - self.base_len, len, output)?;
        }
        Ok(())
    }
}

struct ScratchSource<'a, H> {
    host: &'a H,
    name: &'a str,
}

impl<H: Host> ByteSource for ScratchSource<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.read_scratch_at(self.name, offset, buffer)
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0; len.min(1 << 20) as usize];
        while len != 0 {
            let count = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..count])?;
            output.write_all(&buffer[..count])?;
            offset += count as u64;
            len -= count as u64;
        }
        Ok(())
    }
}

pub(crate) struct Source<'a, H> {
    pub(crate) host: &'a H,
    pub(crate) index: usize,
}

impl<H: Host> ByteSource for Source<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.read_at(self.index, offset, buffer)
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0; len.min(1 << 20) as usize];
        while len != 0 {
            let count = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..count])?;
            output.write_all(&buffer[..count])?;
            offset += count as u64;
            len -= count as u64;
        }
        Ok(())
    }
}
