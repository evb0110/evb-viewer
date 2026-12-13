//! The parsed state of one viewer document, kept between its requests.
//!
//! Every viewer read goes through a `ViewerSourceSession`. A stateless
//! request opens one and drops it; `ReaderRequestRunner` / `FileRequestRunner`
//! keeps one per open document (host session ID), so later pages reuse what
//! earlier pages read: the cross-reference index of each header mode, a
//! byte-range cache, the decoded object streams, and (for encrypted PDFs under
//! `ViewerEncryptionPolicy::DecryptBounded`) the decrypted plaintext buffer.
//!
//! Everything kept derives from the source bytes alone (plus the verified
//! decryption password, if any). The host owns the session's lifetime and
//! closes it when the file's identity changes.
use crate::decrypt::decrypt_source_to_vec;
#[cfg(not(target_family = "wasm"))]
use crate::pdf_source::SOURCE_PDF_OPEN_COUNT;
use crate::pdf_source::{
    ByteSource, ObjectHeaders, RangeCacheSource, Reader, SharedObjectStreams, XrefIndex,
};
use crate::types::{domain_error, Result};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::Object;
use std::io::{self, Write};

/// The decoded object streams a session keeps, against one request's 32 MiB.
const SESSION_OBJECT_STREAM_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// How a `ViewerSourceSession` handles PDFs with a non-null `/Encrypt` trailer
/// entry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ViewerEncryptionPolicy {
    /// Rejects encrypted PDFs with `NativeErrorCode::Encrypted` (preserving
    /// existing `evb-pdf-page-ops.wasm` op 54/55 behavior).
    #[default]
    RefuseEncrypted,
    /// Decrypts ISO 32000-1/2 encrypted PDFs within `MAX_ENCODED_PDF_BYTES`
    /// using the supplied password (or `""` for owner-locked PDFs), after L-02
    /// crypt-filter preflight.
    DecryptBounded,
}

/// Active byte source backing a `ViewerSourceSession`: either the live
/// range-cached host source (plaintext zero-overhead path) or an in-memory
/// decrypted plaintext PDF buffer.
pub enum SessionBytes<'a, S> {
    Range(&'a RangeCacheSource<S>),
    Decrypted(&'a [u8]),
}

impl<S: ByteSource> ByteSource for SessionBytes<'_, S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        match self {
            Self::Range(source) => source.read_at(offset, buffer),
            Self::Decrypted(bytes) => bytes.read_at(offset, buffer),
        }
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Range(source) => source.copy_range(offset, len, output),
            Self::Decrypted(bytes) => bytes.copy_range(offset, len, output),
        }
    }

    fn cached_prefix(&self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        match self {
            Self::Range(source) => source.cached_prefix(offset, max_len),
            Self::Decrypted(_) => None,
        }
    }
}

/// A session holds at most `SESSION_RANGE_CACHE_MAX_BYTES` (2 MiB) of source
/// bytes, `SESSION_OBJECT_STREAM_CACHE_BYTES` (8 MiB) of decoded object
/// streams and two cross-reference indexes, which the xref admission policy
/// bounds. When an encrypted PDF is opened with `DecryptBounded`, it also
/// retains the decrypted plaintext PDF bytes for the lifetime of the session.
pub struct ViewerSourceSession<S> {
    pub source: RangeCacheSource<S>,
    pub len: u64,
    pub indexes: ViewerIndexes,
    encryption_policy: ViewerEncryptionPolicy,
    decrypted: Option<Vec<u8>>,
    decrypted_indexes: Option<ViewerIndexes>,
    was_encrypted: bool,
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// A session for one request (plaintext-only; refuses encrypted PDFs).
    pub fn request(source: S, len: u64) -> Result<Self> {
        Self::open_with_policy(
            RangeCacheSource::new(source),
            len,
            ViewerEncryptionPolicy::RefuseEncrypted,
        )
    }

    /// A session for one request with bounded decryption enabled.
    pub fn request_decrypting(source: S, len: u64) -> Result<Self> {
        Self::open_with_policy(
            RangeCacheSource::new(source),
            len,
            ViewerEncryptionPolicy::DecryptBounded,
        )
    }

    /// A session the request runner keeps between the requests of one source
    /// (plaintext-only; refuses encrypted PDFs).
    pub fn persistent(source: S, len: u64) -> Result<Self> {
        Self::open_with_policy(
            RangeCacheSource::for_session(source),
            len,
            ViewerEncryptionPolicy::RefuseEncrypted,
        )
    }

    /// A persistent session with bounded decryption enabled (used by
    /// `evb-pdf-reader.wasm`).
    pub fn persistent_decrypting(source: S, len: u64) -> Result<Self> {
        Self::open_with_policy(
            RangeCacheSource::for_session(source),
            len,
            ViewerEncryptionPolicy::DecryptBounded,
        )
    }

    /// Retention must not change which streams a read parses eagerly.
    pub fn finish_request(&mut self) {
        self.indexes
            .object_streams
            .borrow_mut()
            .trim_to(SESSION_OBJECT_STREAM_CACHE_BYTES);
        if let Some(indexes) = &mut self.decrypted_indexes {
            indexes
                .object_streams
                .borrow_mut()
                .trim_to(SESSION_OBJECT_STREAM_CACHE_BYTES);
        }
    }

    fn open_with_policy(
        source: RangeCacheSource<S>,
        len: u64,
        encryption_policy: ViewerEncryptionPolicy,
    ) -> Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        SOURCE_PDF_OPEN_COUNT.with(|count| count.set(count.get().saturating_add(1)));
        let indexes = ViewerIndexes::new(&source, len)?;
        Ok(Self {
            source,
            len,
            indexes,
            encryption_policy,
            decrypted: None,
            decrypted_indexes: None,
            was_encrypted: false,
        })
    }

    pub fn source_len(&self) -> u64 {
        self.len
    }

    pub fn was_encrypted(&self) -> bool {
        self.was_encrypted
    }

    /// Ensures the active backing is ready for reading under `headers`.
    ///
    /// For plaintext PDFs (no `/Encrypt` or `/Encrypt null`), this builds only
    /// the sparse xref index and keeps full range-backed reading with zero
    /// full-file allocation. For encrypted PDFs under `DecryptBounded`, this
    /// decrypts the file once (verifying L-02 crypt filters and `password`)
    /// and caches the decrypted plaintext buffer + indexes on the session.
    pub fn prepare_backing(
        &mut self,
        headers: ObjectHeaders,
        password: Option<&str>,
    ) -> Result<()> {
        if self.decrypted.is_some() {
            return Ok(());
        }
        match self.indexes.ensure(&self.source, self.len, headers) {
            Ok(()) => Ok(()),
            Err(error)
                if self.encryption_policy == ViewerEncryptionPolicy::DecryptBounded
                    && error
                        .downcast_ref::<evb_pdf_wasm_support::NativeError>()
                        .is_some_and(|native| native.code == NativeErrorCode::Encrypted) =>
            {
                let Some(plaintext) = decrypt_source_to_vec(&self.source, self.len, password)?
                else {
                    return Err(error);
                };
                let decrypted_indexes =
                    ViewerIndexes::new(plaintext.as_slice(), plaintext.len() as u64)?;
                self.decrypted = Some(plaintext);
                self.decrypted_indexes = Some(decrypted_indexes);
                self.was_encrypted = true;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Returns the active byte source, length, and mutable `ViewerIndexes`
    /// after `prepare_backing` has run.
    pub fn active_backing(&mut self) -> (SessionBytes<'_, S>, u64, &mut ViewerIndexes) {
        if let (Some(bytes), Some(indexes)) = (&self.decrypted, &mut self.decrypted_indexes) {
            (
                SessionBytes::Decrypted(bytes.as_slice()),
                bytes.len() as u64,
                indexes,
            )
        } else {
            (
                SessionBytes::Range(&self.source),
                self.len,
                &mut self.indexes,
            )
        }
    }

    /// Consumes the session into an owned byte source + length + indexes for
    /// single-request page loaders.
    pub(super) fn into_active_parts(self) -> (SessionOwnedBytes<S>, u64, ViewerIndexes) {
        if let (Some(bytes), Some(indexes)) = (self.decrypted, self.decrypted_indexes) {
            let len = bytes.len() as u64;
            (SessionOwnedBytes::Decrypted(bytes), len, indexes)
        } else {
            (
                SessionOwnedBytes::Range(self.source),
                self.len,
                self.indexes,
            )
        }
    }
}

/// Owned byte source variant returned when a `ViewerSourceSession` is consumed.
pub enum SessionOwnedBytes<S> {
    Range(RangeCacheSource<S>),
    Decrypted(Vec<u8>),
}

impl<S: ByteSource> ByteSource for SessionOwnedBytes<S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        match self {
            Self::Range(source) => source.read_at(offset, buffer),
            Self::Decrypted(bytes) => bytes.as_slice().read_at(offset, buffer),
        }
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Range(source) => source.copy_range(offset, len, output),
            Self::Decrypted(bytes) => bytes.as_slice().copy_range(offset, len, output),
        }
    }

    fn cached_prefix(&self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        match self {
            Self::Range(source) => source.cached_prefix(offset, max_len),
            Self::Decrypted(_) => None,
        }
    }
}

/// A source's cross-reference index for each header mode, built on first use,
/// and the decoded object streams its loaders share.
pub struct ViewerIndexes {
    base: u64,
    version: String,
    viewer: Option<XrefIndex>,
    standard: Option<XrefIndex>,
    object_streams: SharedObjectStreams,
}

impl ViewerIndexes {
    /// No index yet, for the source whose header `bytes` begins with.
    pub fn new<B: ByteSource + ?Sized>(bytes: &B, len: u64) -> Result<Self> {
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
    pub fn ensure<B: ByteSource + ?Sized>(
        &mut self,
        bytes: &B,
        len: u64,
        headers: ObjectHeaders,
    ) -> Result<()> {
        self.reader(bytes, len, headers).map(drop)
    }

    /// A reader of `bytes` through `headers`' index, with the shared object
    /// streams for its loader. Encrypted sources are refused here; callers
    /// supporting bounded decryption intercept `NativeErrorCode::Encrypted`
    /// in `ViewerSourceSession::prepare_backing`.
    pub fn reader<'s, B: ByteSource + ?Sized>(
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
