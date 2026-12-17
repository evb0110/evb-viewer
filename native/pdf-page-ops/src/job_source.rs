use evb_native_support::job::Host;
use evb_pdf_reader::pdf_source::ByteSource;
use std::io::{self, Write};

/// Positional access to one immutable input without materializing the whole PDF.
pub fn job_source(host: &impl Host, index: usize) -> impl ByteSource + '_ {
    Source { host, index }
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
