use evb_native_support::job::Host;
use evb_pdf_reader::pdf_source::ByteSource;
use std::io::{self, Write};

/// Positional access to one immutable input without materializing the whole PDF.
pub fn job_source(host: &impl Host, index: usize) -> impl ByteSource + '_ {
    Source { host, index }
}

/// Positional access to a private scratch file without buffering it in memory.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn scratch_source<'a, H: Host>(host: &'a H, name: &'a str) -> impl ByteSource + 'a {
    ScratchSource { host, name }
}

/// Presents `base` (`0..base_len`) followed by an incremental `tail` slice without copying `base`.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct ChainedSource<'a, S> {
    pub(crate) base: &'a S,
    pub(crate) base_len: u64,
    pub(crate) tail: &'a [u8],
}

#[cfg(not(target_family = "wasm"))]
impl<S: ByteSource> ByteSource for ChainedSource<'_, S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if buffer.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if end <= self.base_len {
            return self.base.read_at(offset, buffer);
        }
        if offset >= self.base_len {
            let start = usize::try_from(offset - self.base_len)
                .map_err(|_| io::ErrorKind::UnexpectedEof)?;
            let tail_end = start
                .checked_add(buffer.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            let slice = self
                .tail
                .get(start..tail_end)
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buffer.copy_from_slice(slice);
            return Ok(());
        }
        let first_len =
            usize::try_from(self.base_len - offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        self.base.read_at(offset, &mut buffer[..first_len])?;
        let rest_len = buffer.len() - first_len;
        let slice = self
            .tail
            .get(..rest_len)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buffer[first_len..].copy_from_slice(slice);
        Ok(())
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        if len == 0 {
            return Ok(());
        }
        if offset < self.base_len {
            let take = len.min(self.base_len - offset);
            self.base.copy_range(offset, take, output)?;
            offset += take;
            len -= take;
        }
        if len > 0 {
            let start = usize::try_from(offset - self.base_len)
                .map_err(|_| io::ErrorKind::UnexpectedEof)?;
            let count = usize::try_from(len).map_err(|_| io::ErrorKind::UnexpectedEof)?;
            let slice = self
                .tail
                .get(
                    start
                        ..start
                            .checked_add(count)
                            .ok_or(io::ErrorKind::UnexpectedEof)?,
                )
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            output.write_all(slice)?;
        }
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
struct ScratchSource<'a, H> {
    host: &'a H,
    name: &'a str,
}

#[cfg(not(target_family = "wasm"))]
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
