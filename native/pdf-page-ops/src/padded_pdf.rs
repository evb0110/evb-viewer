//! Synthetic PDFs with a virtual whitespace gap between revisions.
use super::*;

pub(crate) struct PaddedPdf {
    prefix: Vec<u8>,
    pad_len: u64,
    suffix: Vec<u8>,
    pub(crate) bytes_read: std::cell::Cell<u64>,
}
impl PaddedPdf {
    pub(crate) fn new(raw: &[u8], pad_len: u64) -> Self {
        // Keep every offset in the original revision valid, including an
        // xref stream's own entry. Only the appended revision moves.
        let doc = Document::load_mem(raw).unwrap();
        let (root, generation) = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let prev = doc.xref_start;
        let id = doc.max_id + 1;
        let size = id + 1;
        let offset = raw.len() as u64 + pad_len;
        let mut suffix = format!("{id} 0 obj\nnull\nendobj\n").into_bytes();
        let xref = offset + suffix.len() as u64;
        write!(suffix, "xref\n{id} 1\n{offset:010} 00000 n \ntrailer\n<< /Size {size} /Root {root} {generation} R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n").unwrap();
        Self {
            prefix: raw.to_vec(),
            pad_len,
            suffix,
            bytes_read: Default::default(),
        }
    }

    pub(crate) fn total_len(&self) -> u64 {
        self.prefix.len() as u64 + self.pad_len + self.suffix.len() as u64
    }
}
impl ByteSource for PaddedPdf {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        let prefix_len = self.prefix.len() as u64;
        let suffix_start = prefix_len + self.pad_len;
        let total = self.total_len();
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > total)
        {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.bytes_read
            .set(self.bytes_read.get().saturating_add(buffer.len() as u64));
        let mut pos = offset;
        let mut out = buffer;
        if pos < prefix_len && !out.is_empty() {
            let take = (prefix_len - pos).min(out.len() as u64) as usize;
            let start = pos as usize;
            out[..take].copy_from_slice(&self.prefix[start..start + take]);
            pos += take as u64;
            out = &mut out[take..];
        }
        if pos >= prefix_len && pos < suffix_start && !out.is_empty() {
            let take = (suffix_start - pos).min(out.len() as u64) as usize;
            out[..take].fill(b' ');
            pos += take as u64;
            out = &mut out[take..];
        }
        if !out.is_empty() {
            let start = (pos - suffix_start) as usize;
            out.copy_from_slice(&self.suffix[start..start + out.len()]);
        }
        Ok(())
    }

    fn copy_range(
        &self,
        mut offset: u64,
        mut len: u64,
        output: &mut impl Write,
    ) -> std::io::Result<()> {
        let mut buf = [0u8; 64 * 1024];
        while len > 0 {
            let take = len.min(buf.len() as u64) as usize;
            self.read_at(offset, &mut buf[..take])?;
            output.write_all(&buf[..take])?;
            offset += take as u64;
            len -= take as u64;
        }
        Ok(())
    }
}
