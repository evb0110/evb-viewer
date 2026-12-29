//! Witnesses, as `packages/document-store/contentWitness.ts` and `documentPublication.ts` write them.
//!
//! A witness is a space-separated list of facts. The `content-v2:SIZE:HEX` fact names bytes: a SHA-256
//! chain over 64 KiB blocks, each block hashed after the previous digest. The `file-v2:SIZE:MTIME_NS:DEV:INO`
//! fact names one version of a file by the metadata Node's `stat` reports, so the old app and this one
//! compare the same strings.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const BLOCK_BYTES: usize = 64 * 1024;
const READ_BYTES: usize = 64 * BLOCK_BYTES;

/// `createContentHasher`: the witness of bytes fed in order, in chunks of any size.
#[derive(Clone)]
pub struct ContentHasher {
    digest: Option<[u8; 32]>,
    carry: Vec<u8>,
    size: u64,
}

impl Default for ContentHasher {
    fn default() -> Self {
        Self {
            digest: None,
            carry: Vec::with_capacity(BLOCK_BYTES),
            size: 0,
        }
    }
}

impl ContentHasher {
    pub fn update(&mut self, mut bytes: &[u8]) {
        self.size += bytes.len() as u64;
        if !self.carry.is_empty() {
            let take = (BLOCK_BYTES - self.carry.len()).min(bytes.len());
            self.carry.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.carry.len() < BLOCK_BYTES {
                return;
            }
            let block = std::mem::take(&mut self.carry);
            self.chain(&block);
            self.carry = block;
            self.carry.clear();
        }
        let whole = bytes.len() / BLOCK_BYTES * BLOCK_BYTES;
        for block in bytes[..whole].chunks(BLOCK_BYTES) {
            self.chain(block);
        }
        self.carry.extend_from_slice(&bytes[whole..]);
    }

    fn chain(&mut self, block: &[u8]) {
        let mut hash = Sha256::new();
        if let Some(previous) = &self.digest {
            hash.update(previous);
        }
        hash.update(block);
        let mut out = [0u8; 32];
        out.copy_from_slice(&hash.finalize());
        self.digest = Some(out);
    }

    pub fn finish(mut self) -> String {
        if !self.carry.is_empty() {
            let block = std::mem::take(&mut self.carry);
            self.chain(&block);
        }
        let hex = self.digest.as_ref().map(|digest| hex(digest));
        format!("content-v2:{}:{}", self.size, hex.unwrap_or_default())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The content witness of exactly the first `length` bytes of `file`; a file that ends sooner is an error.
pub fn content_of_file(file: &mut File, length: u64) -> io::Result<String> {
    content_of_file_checked(file, length, &|| Ok(()))
}

pub(crate) fn content_of_file_checked(
    file: &mut File,
    length: u64,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<String> {
    let mut hasher = ContentHasher::default();
    check()?;
    read_first(file, length, |bytes| {
        hasher.update(bytes);
        check()
    })?;
    Ok(hasher.finish())
}

/// Opened revisions use a content witness, published revisions a plain SHA-256.
pub(crate) fn reopen_digests(file: &mut File, length: u64) -> io::Result<(String, String)> {
    let mut content = ContentHasher::default();
    let mut hash = Sha256::new();
    read_first(file, length, |bytes| {
        content.update(bytes);
        hash.update(bytes);
        Ok(())
    })?;
    Ok((content.finish(), hex(&hash.finalize())))
}

/// Check every committed prefix of one private file, ignoring any uncommitted tail.
pub(super) fn matches_prefixes(path: &Path, prefixes: &mut [(u64, &str)]) -> io::Result<bool> {
    match prefixes {
        [] => return Ok(true),
        [(length, expected)] => return Ok(content_of_path(path, *length)? == *expected),
        _ => {}
    }
    prefixes.sort_unstable_by_key(|&(length, _)| length);
    let mut file = File::open(path)?;
    super::drill::point("whole-read")?;
    let mut buffer = vec![0; READ_BYTES];
    let mut hasher = ContentHasher::default();
    for group in prefixes.chunk_by(|a, b| a.0 == b.0) {
        let length = group[0].0;
        read_next(&mut file, &mut buffer, hasher.size, length, |bytes| {
            hasher.update(bytes);
            Ok(())
        })?;
        // Finishing chains a partial block. Longer prefixes still need those bytes in the carry.
        let actual = hasher.clone().finish();
        if group.iter().any(|&(_, expected)| actual != expected) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The SHA-256 of exactly the first `length` bytes of `path`.
pub fn sha256_of_path(path: &Path, length: u64) -> io::Result<String> {
    let mut hash = Sha256::new();
    read_first(&mut File::open(path)?, length, |bytes| {
        hash.update(bytes);
        Ok(())
    })?;
    Ok(hex(&hash.finalize()))
}

pub(crate) fn read_first(
    file: &mut File,
    length: u64,
    each: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    super::drill::point("whole-read")?;
    file.seek(SeekFrom::Start(0))?;
    read_next(file, &mut vec![0; READ_BYTES], 0, length, each)
}

fn read_next(
    file: &mut File,
    buffer: &mut [u8],
    start: u64,
    length: u64,
    mut each: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut left = length - start;
    while left > 0 {
        let want = READ_BYTES.min(usize::try_from(left).unwrap_or(READ_BYTES));
        let read = fill(file, &mut buffer[..want])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("content ended at {} of {length} bytes", length - left),
            ));
        }
        #[cfg(test)]
        super::drill::testing::count_read(read as u64);
        each(&buffer[..read])?;
        left -= read as u64;
    }
    Ok(())
}

/// Reads until `into` is full or the file ends, in small pieces: others see that a slow drive goes on.
fn fill(file: &mut File, into: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < into.len() {
        match super::fsio::read_piece(file, &mut into[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

pub fn content_of_path(path: &Path, length: u64) -> io::Result<String> {
    content_of_file(&mut File::open(path)?, length)
}

/// What `read` finds in the file at `path`, given its length. `None` where the file changes while it is read, or
/// the path names another one by then: who deletes a file by its bytes must keep it. A sync program can mark a
/// file without changing it, and a volume can show the time of a rename late, so a file of the same length is
/// read again. Two undisturbed reads must always find the same. A write in the step of the clock in which the
/// file was last changed leaves every time as it was, so the second read starts in a later step: a write during
/// the first one shows in the bytes, and one during the second in the times. FAT tells no last change: there a
/// write during the second read shows only by its modification time, unless the program puts the old one back.
pub fn read_unchanged<T: PartialEq>(
    path: &Path,
    read: impl FnMut(&mut File, u64) -> io::Result<T>,
) -> io::Result<Option<T>> {
    Ok(read_approved(path, read)?.map(|(found, _)| found))
}

/// What one undisturbed read found, and which version of the file it read.
pub struct Look<T> {
    found: T,
    seen: Seen,
    at: Instant,
}

impl<T> Look<T> {
    /// Discard a worker read if the file changed while the caller reclaimed its directory.
    pub fn still_at(self, path: &Path) -> Option<T> {
        (self.seen.lasting()? == approval(path).ok()??).then_some(self.found)
    }

    /// Counts the wait from `at` on.
    pub fn wait_from(&mut self, at: Instant) {
        self.at = at;
    }

    /// Waits until the volume's clock has left the step in which this look saw the file.
    fn wait(&self) {
        self.seen.wait_since(self.at);
    }
}

impl Seen {
    fn wait_since(&self, at: Instant) {
        let left = clock_step(&self.approval).saturating_sub(at.elapsed());
        if !left.is_zero() {
            let _ = super::drill::point("clock-wait");
            std::thread::sleep(left);
        }
    }
}

/// One second in the units `change_time` reports: 100 ns on Windows, 1 ns elsewhere.
const SECOND: i128 = if cfg!(windows) {
    10_000_000
} else {
    1_000_000_000
};

/// Longer than a step of the clock that times the last change of the file with this `approval`: up to 15.6 ms on
/// Windows, 10 on Linux. Some servers and older volumes count whole seconds, which the time itself shows.
fn clock_step(approval: &str) -> Duration {
    let changed = approval.split_once(CHANGED);
    let changed = changed.and_then(|(_, changed)| changed.parse::<i128>().ok());
    match changed {
        Some(changed) if changed % SECOND == 0 => Duration::from_millis(1_050),
        _ => Duration::from_millis(20),
    }
}

/// Reads the file at `path` once. `None` where it changes meanwhile; the flag tells whether its length stayed.
fn look<T>(
    path: &Path,
    read: &mut impl FnMut(&mut File, u64) -> io::Result<T>,
) -> io::Result<(Option<Look<T>>, bool)> {
    let mut file = File::open(path)?;
    let before = stat(&file)?;
    let at = Instant::now();
    let seen = Seen::at(&file, &before);
    let approval = &seen.approval;
    let found = read(&mut file, before.size)?;
    super::drill::point("content-read")?;
    let now = self::approval(path)?;
    let keeps_length = same_length(now.as_deref(), Some(approval));
    let is_steady = approval_of_file(&file)? == *approval && now.as_ref() == Some(approval);
    let look = is_steady.then_some(Look { found, seen, at });
    Ok((look, keeps_length))
}

/// Keep even a weak approval with the bytes until the prepared reader is accepted.
pub(crate) fn reader_proof(path: &Path, approval: &str) -> io::Result<Option<(String, String)>> {
    Ok(look(path, &mut reopen_digests)?
        .0
        .filter(|read| read.seen.approval == approval)
        .map(|read| read.found))
}

/// The first of the two reads of `holds_after`. Who checks many files looks at all of them first, so the wait
/// between the reads passes once.
pub fn first_look(path: &Path) -> Option<Look<String>> {
    look(path, &mut content_of_file).ok()?.0
}

/// As `read_unchanged`, with the `approval` of the file that was read.
pub fn read_approved<T: PartialEq>(
    path: &Path,
    read: impl FnMut(&mut File, u64) -> io::Result<T>,
) -> io::Result<Option<(T, String)>> {
    read_approved_after(None, path, read)
}

/// As `read_unchanged`, by a single undisturbed read. A write during that read can stay unseen, so no file
/// may be replaced or deleted on this alone. With the `Seen::lasting` of the file before the read.
pub fn read_once<T>(
    path: &Path,
    mut read: impl FnMut(&mut File, u64) -> io::Result<T>,
) -> io::Result<Option<(T, Option<String>)>> {
    for _ in 0..3 {
        let (now, keeps_length) = look(path, &mut read)?;
        if let Some(now) = now {
            return Ok(Some((now.found, now.seen.lasting())));
        }
        if !keeps_length {
            break;
        }
    }
    Ok(None)
}

fn read_approved_after<T: PartialEq>(
    first: Option<&Look<T>>,
    path: &Path,
    mut read: impl FnMut(&mut File, u64) -> io::Result<T>,
) -> io::Result<Option<(T, String)>> {
    let mut last: Option<Look<T>> = None;
    for _ in 0..4 {
        let before = last.as_ref().or(first);
        if let Some(before) = before {
            before.wait();
        }
        let (now, keeps_length) = look(path, &mut read)?;
        // A mark set since the last look can be in the present step of the clock again.
        let is_same = before.zip(now.as_ref()).is_some_and(|(before, now)| {
            before.found == now.found && before.seen.approval == now.seen.approval
        });
        if is_same {
            return Ok(now.map(|now| (now.found, now.seen.approval)));
        }
        if !keeps_length {
            break;
        }
        last = now.or(last);
    }
    Ok(None)
}

/// Whether the file at `path` has the `content`, all of it and nothing more, and does not change meanwhile.
pub fn holds(path: &Path, content: &str) -> io::Result<bool> {
    holds_after(None, path, content)
}

/// `holds`, where the `first_look` at the file is done already.
pub fn holds_after(first: Option<&Look<String>>, path: &Path, content: &str) -> io::Result<bool> {
    let found = read_approved_after(first, path, content_of_file)?;
    Ok(found.is_some_and(|(found, _)| found == content))
}

/// Whether the first `length` bytes of both files are the same; a file that ends sooner is an error.
pub fn same_bytes(left: &Path, right: &Path, length: u64) -> io::Result<bool> {
    same_as_file(left, &mut File::open(right)?, length)
}

/// `same_bytes` with a file that is already open and not read yet.
pub fn same_as_file(left: &Path, right: &mut File, length: u64) -> io::Result<bool> {
    compare(left, right, length, |_| true)
}

/// `same_bytes`, with the SHA-256 of those bytes; `None` when they differ.
pub fn same_bytes_hash(left: &Path, right: &Path, length: u64) -> io::Result<Option<String>> {
    let mut hash = Sha256::new();
    let same = compare(left, &mut File::open(right)?, length, |bytes| {
        hash.update(bytes);
        true
    })?;
    Ok(same.then(|| hex(&hash.finalize())))
}

/// `each` gets the bytes in order while both files have the same. Return false to stop.
pub(crate) fn compare(
    left: &Path,
    right: &mut File,
    length: u64,
    mut each: impl FnMut(&[u8]) -> bool,
) -> io::Result<bool> {
    let mut left = File::open(left)?;
    let mut buffers = (vec![0; READ_BYTES], vec![0; READ_BYTES]);
    let mut rest = length;
    while rest > 0 {
        let count = READ_BYTES.min(usize::try_from(rest).unwrap_or(READ_BYTES));
        if fill(&mut left, &mut buffers.0[..count])? < count
            || fill(right, &mut buffers.1[..count])? < count
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        #[cfg(test)]
        super::drill::testing::count_read(count as u64);
        if buffers.0[..count] != buffers.1[..count] || !each(&buffers.0[..count]) {
            return Ok(false);
        }
        rest -= count as u64;
    }
    Ok(true)
}

/// What Node's bigint `stat` reports of a file, as far as the store compares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    pub mtime_ns: i128,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    /// Recorded in replacement journals; recovery never compares it (`allowBackupMetadataChange`).
    pub ctime_ns: i128,
}

impl Stat {
    /// `metadataFact`: size, modification time in nanoseconds, device and file id.
    pub fn fact(&self) -> String {
        let ino = self.told_ino();
        format!("file-v2:{}:{}:{}:{ino}", self.size, self.mtime_ns, self.dev)
    }

    /// 0 on a volume that gives its files no id.
    pub fn told_ino(&self) -> u64 {
        #[cfg(not(test))]
        let ino = self.ino;
        #[cfg(test)]
        let ino = super::drill::testing::file_id(self.ino);
        ino
    }
}

/// The size and modification time in nanoseconds a witness names, if it names a file version.
pub fn size_and_mtime(witness: &str) -> Option<(u64, i128)> {
    let fact = witness
        .split(' ')
        .find_map(|fact| fact.strip_prefix("file-v2:"))?;
    let mut parts = fact.split(':');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

#[cfg(unix)]
pub fn stat(file: &File) -> io::Result<Stat> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    let ns = |sec: i64, nsec: i64| i128::from(sec) * 1_000_000_000 + i128::from(nsec);
    Ok(Stat {
        size: meta.size(),
        mtime_ns: ns(meta.mtime(), meta.mtime_nsec()),
        dev: meta.dev(),
        ino: meta.ino(),
        nlink: meta.nlink(),
        ctime_ns: ns(meta.ctime(), meta.ctime_nsec()),
    })
}

/// On Windows Node reports the volume serial number as the device and the file index as the id.
#[cfg(windows)]
pub fn stat(file: &File) -> io::Result<Stat> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call and `info` is a valid, writable out pointer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let written = join(
        info.ftLastWriteTime.dwHighDateTime,
        info.ftLastWriteTime.dwLowDateTime,
    );
    let mtime_ns = (i128::from(written) - 116_444_736_000_000_000) * 100;
    Ok(Stat {
        size: join(info.nFileSizeHigh, info.nFileSizeLow),
        mtime_ns,
        dev: u64::from(info.dwVolumeSerialNumber),
        ino: join(info.nFileIndexHigh, info.nFileIndexLow),
        nlink: u64::from(info.nNumberOfLinks),
        ctime_ns: mtime_ns,
    })
}

#[cfg(not(any(unix, windows)))]
pub fn stat(_file: &File) -> io::Result<Stat> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no file identity on this platform",
    ))
}

pub fn metadata_fact(file: &File) -> io::Result<String> {
    stat(file).map(|stat| stat.fact())
}

/// Opens `path` for reading metadata only, so a reader that denies writers on Windows still answers.
pub fn open_for_metadata(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

/// The `stat` of what `path` names, following links as Node's `stat` does; `None` when nothing is there.
pub fn path_stat(path: &Path) -> io::Result<Option<Stat>> {
    match open_for_metadata(path) {
        Ok(file) => stat(&file).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Leads the fact of a file's last change of any kind, which only `approval` adds.
const CHANGED: &str = " changed-v1:";

/// The last change where the system does not tell it. It equals no other one, itself included.
const UNKNOWN: &str = "unknown";

/// The version of `path` a reader approves replacing: its metadata fact, and when the system last saw the
/// file change. A program can put the modification time back after a write, but not this one.
pub fn approval(path: &Path) -> io::Result<Option<String>> {
    match open_for_metadata(path) {
        Ok(file) => approval_of_file(&file).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The `approval` of an open file.
pub fn approval_of_file(file: &File) -> io::Result<String> {
    Ok(approval_of(file, &stat(file)?))
}

/// The `approval` of an open file whose `stat` was just read.
pub(crate) fn open_approval(file: &File, stat: &Stat) -> (String, bool) {
    let seen = Seen::at(file, stat);
    let lasting = seen.is_lasting();
    (seen.approval, lasting)
}

pub fn approval_of(file: &File, stat: &Stat) -> String {
    open_approval(file, stat).0
}

/// Longer than a step of any clock that times files: 2 s on whole-second volumes, 200 ms on sub-second ones.
const LONGEST_STEP: Duration = Duration::from_secs(2);
const SUBSECOND_STEP: Duration = Duration::from_millis(200);

fn lasting_step(changed: i128) -> Duration {
    if changed % SECOND == 0 {
        LONGEST_STEP
    } else {
        SUBSECOND_STEP
    }
}

/// What the system told of a file at one moment.
pub struct Seen {
    approval: String,
    is_lasting: AtomicBool,
}

impl Seen {
    fn is_lasting(&self) -> bool {
        self.is_lasting.load(Ordering::Acquire)
    }

    /// `None` when nothing is at `path`.
    pub fn at_path(path: &Path) -> io::Result<Option<Self>> {
        match open_for_metadata(path) {
            Ok(file) => Ok(Some(Self::at(&file, &stat(&file)?))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// How long to wait before `Self::lasting` can succeed for `path`, or `None` when this volume
    /// cannot prove the file lasting at all.
    pub(crate) fn wait_until_lasting(path: &Path) -> io::Result<Option<Duration>> {
        let file = match open_for_metadata(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let stat = stat(&file)?;
        let seen = Self::at(&file, &stat);
        if seen.is_lasting() {
            return Ok(Some(Duration::ZERO));
        }
        if !seen.recent_local(&file) {
            return Ok(None);
        }
        let changed = seen
            .approval
            .split_once(CHANGED)
            .and_then(|(_, changed)| changed.parse::<i128>().ok());
        let step = changed.map_or(LONGEST_STEP, lasting_step);
        let margin = Duration::from_millis(10);
        let remaining = changed
            .and_then(|changed| {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
                #[cfg(test)]
                let now = now + super::drill::testing::later();
                let now_ns = i128::try_from(now.as_nanos()).ok()?;
                let target = since_epoch(changed) + step.as_nanos() as i128;
                let left_ns = (target - now_ns).max(0) as u64;
                Some(Duration::from_nanos(left_ns) + margin)
            })
            .unwrap_or(step + margin);
        Ok(Some(remaining.min(step + margin)))
    }

    pub(crate) fn at(file: &File, stat: &Stat) -> Self {
        let changed = super::drill::point("change-time")
            .and_then(|()| change_time(file, stat))
            .ok()
            .flatten();
        #[cfg(test)]
        let changed = changed.map(|time| super::drill::testing::clock(time, stat));
        let is_past = changed.is_some_and(|changed| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            #[cfg(test)]
            let now = now.map(|now| now + super::drill::testing::later());
            let step = lasting_step(changed);
            now.ok()
                .and_then(|now| i128::try_from(now.saturating_sub(step).as_nanos()).ok())
                .is_some_and(|now| since_epoch(changed) < now)
        });
        let changed = changed.map_or_else(|| UNKNOWN.into(), |changed| changed.to_string());
        let fact = stat.fact();
        Self {
            is_lasting: AtomicBool::new(
                is_past && file_id(&fact).is_some() && keeps_our_time(file),
            ),
            approval: format!("{fact}{CHANGED}{changed}"),
        }
    }

    pub(crate) fn approval(&self) -> &str {
        &self.approval
    }

    /// A local change time exists but was too recent at opening to stand for the bytes.
    pub(crate) fn recent_local(&self, file: &File) -> bool {
        !self.is_lasting()
            && tells_last_change(&self.approval)
            && file_id(self.fact()).is_some()
            && keeps_our_time(file)
    }

    pub fn proves(&self, now: &str) -> bool {
        self.is_lasting() && self.approval == now
    }

    /// Marks this opening observation lasting once a later undisturbed read proved the same approval.
    pub(crate) fn prove_lasting(&self, approval: &str) -> bool {
        if self.approval == approval {
            self.is_lasting.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub(crate) fn lasting_approval(&self) -> Option<&str> {
        self.is_lasting().then_some(self.approval.as_str())
    }

    /// Bracket a worker read. Two missing change times leave only the metadata fact
    /// to compare, which cannot authorize skipping a later content check.
    pub fn admits(&self, file: &File) -> bool {
        approval_of_file(file).is_ok_and(|now| now == self.approval)
    }

    /// On a weak clock compare a second read of the held file, even if its name now refers elsewhere.
    pub fn confirms_copy(
        &self,
        file: &mut File,
        started: Instant,
        digest: &str,
    ) -> io::Result<bool> {
        if !self.admits(file) {
            return Ok(false);
        }
        if self.is_lasting() {
            return Ok(true);
        }
        self.wait_since(started);
        let length = file.metadata()?.len();
        Ok(content_of_file(file, length)? == digest && self.admits(file))
    }

    pub fn fact(&self) -> &str {
        approved_fact(&self.approval).unwrap_or(&self.approval)
    }

    /// The approval, if a file that still has it later has not changed since this look. That takes a real file
    /// id, and a last change so long before the look that every later one shows another time. The clock that
    /// times the file must be the one of this computer to tell.
    pub fn lasting(self) -> Option<String> {
        self.is_lasting().then_some(self.approval)
    }
}

/// The nanoseconds from 1970 to a `change_time`, which Windows counts in 100 ns from 1601.
fn since_epoch(changed: i128) -> i128 {
    if cfg!(windows) {
        (changed - 116_444_736_000_000_000) * 100
    } else {
        changed
    }
}

/// Whether this computer times the changes of the file, not a server or another program. `false` where unsure.
#[cfg(target_os = "linux")]
fn keeps_our_time(file: &File) -> bool {
    // The ext family, XFS, Btrfs, F2FS, ZFS, tmpfs and overlayfs.
    volume_type(file).is_ok_and(|kind| {
        [
            0xef53,
            0x5846_5342,
            0x9123_683e,
            0xf2f5_2010,
            0x2fc1_2fc1,
            0x0102_1994,
            0x794c_7630,
        ]
        .contains(&kind)
    })
}

#[cfg(target_os = "macos")]
fn keeps_our_time(file: &File) -> bool {
    matches!(volume(file), Ok(Volume::Native))
}

/// Only a local volume has a name with a GUID.
#[cfg(windows)]
fn keeps_our_time(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_GUID};
    // SAFETY: the handle stays open for the call, and a length of zero lets nothing be written.
    let needed = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            VOLUME_NAME_GUID,
        )
    };
    needed != 0
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn keeps_our_time(_file: &File) -> bool {
    false
}

/// Whether two approvals prove that nothing changed the file between them.
pub fn proves_unchanged(left: &str, right: &str) -> bool {
    left == right && tells_last_change(left)
}

fn tells_last_change(approval: &str) -> bool {
    approval
        .split_once(CHANGED)
        .is_some_and(|(_, changed)| changed != UNKNOWN)
}

/// The version of `path` as a reader just chose it: its `approval`, or where that proves nothing, its content.
/// Can read the whole file.
pub fn choice(path: &Path) -> io::Result<Option<String>> {
    match approval(path)? {
        Some(approval) if !tells_last_change(&approval) => file_witness(path, true),
        approval => Ok(approval),
    }
}

/// A sync client can move the change time on every probe, even after the
/// chooser asked again. Require two matching reads under stable file
/// numbers in that case. This never supplies a reusable stamp.
pub(super) fn holds_choice(path: &Path, content: &str) -> io::Result<bool> {
    let Some(seen) = Seen::at_path(path)? else {
        return Ok(false);
    };
    if approval(path)?.as_ref() == Some(&seen.approval) {
        return holds(path, content);
    }
    let at = Instant::now();
    for second in [false, true] {
        if second {
            seen.wait_since(at);
        }
        let mut file = File::open(path)?;
        let before = stat(&file)?;
        if before.fact() != seen.fact() || content_of_file(&mut file, before.size)? != content {
            return Ok(false);
        }
        super::drill::point("content-read")?;
        if metadata_fact(&file)? != seen.fact() || path_fact(path)?.as_deref() != Some(seen.fact())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether another program made or wrote the file at `path` after `closed`, when the chooser gave this name to the reader,
/// and before now. The question of the system whether to replace the file cannot have been about it then.
/// A drive whose clock is wrong says no more than one that does not tell when a file was made.
pub fn came_since(path: &Path, closed: std::time::SystemTime) -> bool {
    let Ok(found) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let now = std::time::SystemTime::now();
    let times = [found.created(), found.modified()];
    times
        .into_iter()
        .flatten()
        .any(|time| time > closed && time <= now)
}

/// The content of the file a reader approved by `approval`; `None` where it is another one by now, or changes
/// while it is read. Reads the whole file.
pub fn approved_content(path: &Path, approved: &str) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let found = approval_of_file(&file)?;
    if !proves_unchanged(&found, approved) {
        return Ok(None);
    }
    let length = file.metadata()?.len();
    let content = content_of_file(&mut file, length)?;
    Ok((approval_of_file(&file)? == found).then_some(content))
}

#[cfg(not(windows))]
fn change_time(file: &File, stat: &Stat) -> io::Result<Option<i128>> {
    let is_told = match volume(file)? {
        Volume::Native => true,
        Volume::Fat => false,
        Volume::Relayed => stat.ctime_ns != stat.mtime_ns,
    };
    Ok(is_told.then_some(stat.ctime_ns))
}

/// Who answers for the time of the last change.
#[cfg(not(windows))]
enum Volume {
    Native,
    /// FAT and exFAT store none, and the system answers the modification time.
    Fat,
    /// A server or another program, which may have none and then answers the modification time.
    Relayed,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn volume_info(file: &File) -> io::Result<libc::statfs> {
    use std::os::fd::AsRawFd;
    // SAFETY: an all-zero statfs is a valid value of this plain C struct.
    let mut info: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor stays open for the call and `info` is a valid, writable out pointer.
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(target_os = "linux")]
fn volume_type(file: &File) -> io::Result<u32> {
    Ok(volume_info(file)?.f_type as u32)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn volume(file: &File) -> io::Result<Volume> {
    #[cfg(target_os = "linux")]
    return Ok(match volume_type(file)? {
        // MSDOS_SUPER_MAGIC and EXFAT_SUPER_MAGIC.
        0x4d44 | 0x2011_bab0 => Volume::Fat,
        // SMB, CIFS, SMB2 and FUSE.
        0x517b | 0xff53_4d42 | 0xfe53_4d42 | 0x6573_5546 => Volume::Relayed,
        _ => Volume::Native,
    });
    #[cfg(target_os = "macos")]
    {
        let name: Vec<u8> = volume_info(file)?
            .f_fstypename
            .iter()
            .map(|&byte| byte as u8)
            .take_while(|&byte| byte != 0)
            .collect();
        Ok(match name.as_slice() {
            b"msdos" | b"exfat" => Volume::Fat,
            b"apfs" | b"hfs" => Volume::Native,
            _ => Volume::Relayed,
        })
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn volume(_file: &File) -> io::Result<Volume> {
    Ok(Volume::Native)
}

#[cfg(windows)]
fn change_time(file: &File, _stat: &Stat) -> io::Result<Option<i128>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    // SAFETY: an all-zero FILE_BASIC_INFO is a valid value of this plain C struct.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, and `info` is writable and of the size given.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // FAT and some shares answer zero.
    Ok((info.ChangeTime != 0).then(|| info.ChangeTime.into()))
}

/// Whether the file at `path` is still the one a reader approved, by its `approval` or its `file_witness`.
pub fn is_approved(path: &Path, version: Option<&str>) -> io::Result<bool> {
    Ok(match version {
        Some(version) if content_fact(version).is_some() => {
            same(path_fact(path)?.as_deref(), Some(version))
        }
        Some(version) => approval(path)?.is_some_and(|found| proves_unchanged(&found, version)),
        None => approval(path)?.is_none(),
    })
}

/// The metadata fact of an `approval`; `None` for a version that names no last change.
pub fn approved_fact(version: &str) -> Option<&str> {
    version.split_once(CHANGED).map(|(fact, _)| fact)
}

/// The metadata fact of the file at `path`; `None` when nothing is there.
pub fn path_fact(path: &Path) -> io::Result<Option<String>> {
    Ok(path_stat(path)?.map(|stat| stat.fact()))
}

/// `fileWitness`: the metadata fact and, with `content`, the content witness too (one full read).
pub fn file_witness(path: &Path, content: bool) -> io::Result<Option<String>> {
    let Some(fact) = path_fact(path)? else {
        return Ok(None);
    };
    if !content {
        return Ok(Some(fact));
    }
    let length = std::fs::metadata(path)?.len();
    Ok(Some(format!("{fact} {}", content_of_path(path, length)?)))
}

/// The `content-v2:` fact of a witness, if it carries one.
pub fn content_fact(witness: &str) -> Option<&str> {
    witness
        .split(' ')
        .find(|fact| fact.starts_with("content-v2:"))
}

/// `sameWitness`: by content when both carry it, otherwise by their other facts.
pub fn same(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if let (Some(left), Some(right)) = (content_fact(left), content_fact(right)) {
        return left == right;
    }
    let other = |witness: &str| {
        witness
            .split(' ')
            .filter(|fact| !fact.starts_with("content-v2:"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let left = other(left);
    !left.is_empty() && left == other(right)
}

/// Device and file id of the `file-v2` fact in `witness`, when the file system gives one.
pub fn file_id(witness: &str) -> Option<(u64, u64)> {
    let fact = witness
        .split(' ')
        .find_map(|fact| fact.strip_prefix("file-v2:"))?;
    let mut ids = fact.rsplit(':').map(|id| id.parse().ok());
    let (ino, dev) = (ids.next()??, ids.next()??);
    (ino != 0).then_some((dev, ino))
}

/// `renumbered`: two `file-v2` facts that differ in the file id alone, as a rename on FAT32 under Windows does.
pub fn renumbered(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    let without_id = |fact: &str| fact.rsplit_once(':').map(|(head, _)| head.to_string());
    left != right
        && left.starts_with("file-v2:")
        && without_id(left).is_some()
        && without_id(left) == without_id(right)
}

/// Some volumes renumber files, so the size and time decide where only the file id differs.
pub fn is_version(fact: &str, baseline: &str) -> bool {
    same(Some(fact), Some(baseline)) || renumbered(Some(fact), Some(baseline))
}

/// Whether the file at `path` is there and still the version `baseline` names.
pub fn holds_version(path: &Path, baseline: &str) -> bool {
    matches!(path_fact(path), Ok(Some(fact)) if is_version(&fact, baseline))
}

/// Whether two witnesses name one version of a file by its size and time, whatever its device and file id:
/// a backup, a sync program or a move to another disk or computer numbers the same file anew. Contents that
/// both know must be the same.
pub fn same_version(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    if let (Some(left), Some(right)) = (content_fact(left), content_fact(right))
        && left != right
    {
        return false;
    }
    let version = |witness: &str| {
        let fact = witness
            .split(' ')
            .find_map(|fact| fact.strip_prefix("file-v2:"))?;
        let mut parts = fact.split(':');
        Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
    };
    version(left).is_some_and(|left| version(right) == Some(left))
}

/// Whether two witnesses name files of one length. With another time or other numbers that can still be one
/// file: a sync program marks it, and FAT on macOS 15 shows the time of a rename seconds later. Then only its
/// bytes tell, so who takes it for the same must read it.
pub fn same_length(left: Option<&str>, right: Option<&str>) -> bool {
    let length = |witness: &str| {
        let fact = witness
            .split(' ')
            .find_map(|fact| fact.strip_prefix("file-v2:"))?;
        fact.split(':').next().map(str::to_owned)
    };
    let left = left.and_then(length);
    left.is_some() && left == right.and_then(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic bytes: what `old-reader-check.mjs --witness-goldens` feeds the TypeScript hasher.
    pub(crate) fn pattern(length: usize) -> Vec<u8> {
        let mut state = 0x2545_f491u32;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 24) as u8
            })
            .collect()
    }

    /// Goldens recorded from `contentWitness.ts` over `pattern(length)` (W3), by
    /// `desktop/scripts/old-reader-check.mjs --witness-goldens desktop/src/store/goldens`.
    const GOLDENS: &[(usize, &str)] = &[
        (0, "content-v2:0:"),
        (1, include_str!("goldens/witness-1.txt")),
        (65_536, include_str!("goldens/witness-65536.txt")),
        (65_537, include_str!("goldens/witness-65537.txt")),
        (4_194_311, include_str!("goldens/witness-4194311.txt")),
    ];

    #[test]
    fn matches_the_typescript_witness_in_any_chunking() {
        for (length, expected) in GOLDENS {
            let bytes = pattern(*length);
            let mut whole = ContentHasher::default();
            whole.update(&bytes);
            assert_eq!(whole.finish(), expected.trim(), "length {length}");
            let mut pieces = ContentHasher::default();
            for chunk in bytes.chunks(7_919) {
                pieces.update(chunk);
            }
            assert_eq!(
                pieces.finish(),
                expected.trim(),
                "length {length} in pieces"
            );
        }
    }

    #[test]
    fn compares_by_content_then_by_metadata() {
        let content = "content-v2:3:abc";
        assert!(same(
            Some(content),
            Some("file-v2:3:1:2:3 content-v2:3:abc")
        ));
        assert!(!same(Some(content), Some("content-v2:3:abd")));
        assert!(same(Some("file-v2:3:1:2:3"), Some("file-v2:3:1:2:3")));
        assert!(!same(Some("file-v2:3:1:2:3"), Some(content)));
        assert!(!same(None, Some(content)));
        assert!(renumbered(Some("file-v2:3:1:2:3"), Some("file-v2:3:1:2:4")));
        assert!(!renumbered(
            Some("file-v2:3:1:2:3"),
            Some("file-v2:3:1:9:3")
        ));
        assert_eq!(file_id("content-v2:3:abc file-v2:3:1:2:4"), Some((2, 4)));
        assert_eq!(file_id("file-v2:3:1:2:0"), None);
        assert_eq!(file_id(content), None);
        let moved = |right| same_version(Some("file-v2:3:1:2:3"), Some(right));
        assert!(moved("file-v2:3:1:9:3") && moved("file-v2:3:1:2:4") && moved("file-v2:3:1:9:4"));
        assert!(moved("file-v2:3:1:9:4 content-v2:3:abc"));
        assert!(!moved("file-v2:4:1:2:3") && !moved("file-v2:3:2:2:3") && !moved(content));
        assert!(!same_version(
            Some("file-v2:3:1:2:3 content-v2:3:abc"),
            Some("file-v2:3:1:2:3 content-v2:3:abd")
        ));
        assert!(!same_version(None, None));
    }

    #[test]
    fn a_clock_of_whole_seconds_is_waited_for_longer() {
        let second = if cfg!(windows) {
            10_000_000i128
        } else {
            1_000_000_000
        };
        let step = |changed: &str| clock_step(&format!("file-v2:1:2:3:4{CHANGED}{changed}"));
        assert!(step(&(second * 1_700_000_000).to_string()) > Duration::from_secs(1));
        assert!(step(&(second * 1_700_000_000 + 1).to_string()) < Duration::from_millis(50));
        assert!(step(UNKNOWN) < Duration::from_millis(50));
    }

    /// The metadata fact equals the one Node's `fs.statSync(path, { bigint: true })` reports, where Node runs.
    #[test]
    fn metadata_fact_matches_node() {
        let dir = crate::store::testing::scratch("fact");
        let path = dir.join("fact.pdf");
        std::fs::write(&path, b"%PDF-1.7\n").unwrap();
        let script = "const s=require('fs').statSync(process.argv[1],{bigint:true});\
                      process.stdout.write(`file-v2:${s.size}:${s.mtimeNs}:${s.dev}:${s.ino}`)";
        let Ok(output) = std::process::Command::new("node")
            .args(["-e", script])
            .arg(&path)
            .output()
        else {
            eprintln!("node is not installed: the fact is checked against Node elsewhere");
            return;
        };
        assert!(output.status.success());
        assert_eq!(
            path_fact(&path).unwrap().unwrap(),
            String::from_utf8(output.stdout).unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
