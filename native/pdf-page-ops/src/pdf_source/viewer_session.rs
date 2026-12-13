//! The parsed state of one viewer document, kept between its requests.
//!
//! Every viewer read goes through a `ViewerSourceSession`. A stateless
//! request opens one and drops it; `FileRequestRunner` keeps one per open
//! document (host session ID), so later pages reuse what earlier pages read:
//! the cross-reference index of each header mode, a byte-range cache and the
//! decoded object streams. Each request still loads its own objects from the
//! page tree outward, so nothing a request parses depends on earlier ones.
//!
//! Everything kept derives from the source bytes alone. The host owns the
//! session's lifetime and closes it when the file's identity changes.
#[cfg(test)]
use crate::pdf_source::SOURCE_PDF_OPEN_COUNT;
use crate::pdf_source::{
    ByteSource, ObjectHeaders, RangeCacheSource, Reader, SharedObjectStreams, XrefIndex,
};
use crate::types::{domain_error, Result};
use evb_native_support::NativeErrorCode;
use lopdf::Object;

/// The decoded object streams a session keeps, against one request's 32 MiB.
const SESSION_OBJECT_STREAM_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// A session holds at most `SESSION_RANGE_CACHE_MAX_BYTES` (2 MiB) of source
/// bytes, `SESSION_OBJECT_STREAM_CACHE_BYTES` (8 MiB) of decoded object
/// streams and two cross-reference indexes, which the xref admission policy
/// bounds.
pub(crate) struct ViewerSourceSession<S> {
    pub(super) source: RangeCacheSource<S>,
    pub(super) len: u64,
    pub(super) indexes: ViewerIndexes,
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// A session for one request.
    pub(crate) fn request(source: S, len: u64) -> Result<Self> {
        Self::open(RangeCacheSource::new(source), len)
    }

    /// A session the request runner keeps between the requests of one source.
    pub(crate) fn persistent(source: S, len: u64) -> Result<Self> {
        Self::open(RangeCacheSource::for_session(source), len)
    }

    /// Retention must not change which streams a read parses eagerly.
    pub(crate) fn finish_request(&mut self) {
        self.indexes
            .object_streams
            .borrow_mut()
            .trim_to(SESSION_OBJECT_STREAM_CACHE_BYTES);
    }

    fn open(source: RangeCacheSource<S>, len: u64) -> Result<Self> {
        #[cfg(test)]
        SOURCE_PDF_OPEN_COUNT.with(|count| count.set(count.get().saturating_add(1)));
        let indexes = ViewerIndexes::new(&source, len)?;
        Ok(Self {
            source,
            len,
            indexes,
        })
    }

    pub(crate) fn source_len(&self) -> u64 {
        self.len
    }
}

/// A source's cross-reference index for each header mode, built on first use,
/// and the decoded object streams its loaders share.
pub(super) struct ViewerIndexes {
    base: u64,
    version: String,
    viewer: Option<XrefIndex>,
    standard: Option<XrefIndex>,
    object_streams: SharedObjectStreams,
}

impl ViewerIndexes {
    /// No index yet, for the source whose header `bytes` begins with.
    pub(super) fn new<B: ByteSource + ?Sized>(bytes: &B, len: u64) -> Result<Self> {
        let reader = Reader::new(bytes, len)?;
        Ok(Self {
            base: reader.base,
            version: reader.version,
            viewer: None,
            standard: None,
            object_streams: SharedObjectStreams::default(),
        })
    }

    /// Builds `headers`' index from `bytes` unless it is built.
    pub(super) fn ensure<B: ByteSource + ?Sized>(
        &mut self,
        bytes: &B,
        len: u64,
        headers: ObjectHeaders,
    ) -> Result<()> {
        self.reader(bytes, len, headers).map(drop)
    }

    /// A reader of `bytes` through `headers`' index, with the shared object
    /// streams for its loader. Encrypted sources are refused: viewer reads
    /// take decrypted input.
    pub(super) fn reader<'s, B: ByteSource + ?Sized>(
        &'s mut self,
        bytes: &'s B,
        len: u64,
        headers: ObjectHeaders,
    ) -> Result<(Reader<'s, B>, &'s XrefIndex, SharedObjectStreams)> {
        let reader = Reader {
            bytes,
            len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let slot = match headers {
            ObjectHeaders::Viewer => &mut self.viewer,
            ObjectHeaders::Standard => &mut self.standard,
        };
        if slot.is_none() {
            let index = reader.index()?;
            if index
                .trailer
                .get(b"Encrypt")
                .is_ok_and(|value| !matches!(value, Object::Null))
            {
                return Err(domain_error(
                    NativeErrorCode::Encrypted,
                    "Range-backed viewer reads require decrypted input",
                ));
            }
            *slot = Some(index);
        }
        let index = slot.as_ref().expect("index built above");
        Ok((reader, index, self.object_streams.clone()))
    }
}
