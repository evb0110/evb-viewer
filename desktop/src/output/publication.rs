//! A batch is recoverable, not atomic across files. Before the first promotion, record the
//! identities of all staged files and any originals. Only the live owner rolls back. Recovery
//! leaves visible names alone and restores displaced originals exclusively. Never claim a later writer's bytes: a file is
//! removed only when it holds the recorded content. Size and time can survive a change, and a move can give
//! a file another id on FAT and some shares.
use crate::store::kept_notices::{self, KeptCause, KeptOriginal};
use crate::{
    jobs::scratch::{self, OwnedScratch},
    store::{attributes, drill, fsio, guard, lease, publication, reach, replace, witness},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek as _, Write},
    path::{Path, PathBuf},
    time::Instant,
};

pub(super) const COPY_BLOCK: usize = 256 * 1024;
const PLAN: &str = "plan.json";
const COMMIT: &str = "committed";
/// Why a record is not settled yet, as the reader was last told.
const TOLD: &str = "told";
const MAX_PLAN_BYTES: u64 = 64 * 1024 * 1024;

/// A place the reader approved, with the file that was there then. Only `select` makes one, and it is
/// called once the chooser has closed. `output::in_time` refuses what came before that call.
pub struct Destination {
    path: PathBuf,
    /// The `witness::choice` of the file the export may replace.
    before: Option<String>,
}

enum CancelUntil {
    Replacement,
    CommitRecord,
}

#[derive(Deserialize)]
pub(super) struct Part {
    #[serde(default)]
    pub suffix: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Kept {
    pub target: PathBuf,
    pub copy: PathBuf,
    /// The export is at `target`. Otherwise another program's file is.
    pub exported: bool,
    receipt: Option<(PathBuf, KeptOriginal)>,
}

impl Kept {
    pub(super) fn from_notice(notice: KeptOriginal, folder: Option<&Path>, exported: bool) -> Self {
        Self {
            target: notice.original.clone(),
            copy: notice.kept.clone(),
            exported,
            receipt: folder.map(|dir| (dir.to_owned(), notice)),
        }
    }

    pub fn notice(&self, strings: &crate::shell::catalog::Strings) -> String {
        if let Some((_, notice)) = &self.receipt
            && notice.cause == KeptCause::Unverified
        {
            return kept_notices::format_notice(notice, strings);
        }
        if self.exported {
            return crate::ocr::session::fill(
                strings.text("errors.save.savedOtherKept"),
                &[("fileName", self.copy.display().to_string())],
            );
        }
        crate::ocr::session::fill(
            strings.text("errors.export.originalKept"),
            &[
                ("file", self.target.display().to_string()),
                ("kept", self.copy.display().to_string()),
            ],
        )
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    Failed(io::Error),
    Kept(io::Error, Vec<Kept>),
    Recovery(io::Error, Vec<PathBuf>),
    Unconfirmed(io::Error, Vec<PathBuf>),
}

#[derive(Debug)]
enum PromotionError {
    Failed(io::Error),
    Unconfirmed(io::Error),
}

impl From<io::Error> for PromotionError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

fn check_target(path: &Path, store: &Path) -> io::Result<()> {
    if !path.is_absolute() || guard::reserved_for_output(path, store)? {
        return Err(fsio::invalid("Invalid output destination"));
    }
    fsio::assert_no_symlink(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(fsio::invalid("Expected a regular output file")),
        Err(error) if !fsio::is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Whether an export would overwrite `input` by replacing the file at `path`. In doubt it would.
fn is_source(input: &Path, path: &Path) -> bool {
    let read = fs::canonicalize(input).unwrap_or_else(|_| input.to_owned());
    fsio::leads_to_one_file(input, path) || fsio::is_proved_same_file(&read, path).unwrap_or(true)
}

impl Destination {
    /// Compare with the chooser's witness, even when a protected file has moved.
    pub(super) fn check_originals(&self, source: &super::Source) -> io::Result<()> {
        if source
            .originals
            .iter()
            .any(|own| own.matches(&self.path, self.before.as_deref()))
        {
            return Err(fsio::invalid("The output cannot replace its source"));
        }
        Ok(())
    }

    pub(super) fn existed(&self) -> bool {
        self.before.is_some()
    }

    /// Only the exact path returned by the chooser can replace a file. A name that appears
    /// or changes while the engine renders has never been approved for replacement.
    pub(super) fn select(path: &Path, inputs: &[&Path], store: &Path) -> io::Result<Self> {
        drill::point("chooser-closed")?;
        let path = fsio::resolve_destination(path)?;
        check_target(&path, store)?;
        // The one who asked for an earlier write may have stopped waiting for it, but it can still change
        // the file until it lets go.
        if lease::restoring(&path) || lease::is_held(&path) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "This app is still writing the file",
            ));
        }
        // A file that appears after this look is not approved, so nobody checks it.
        let before = witness::choice(&path, true)?;
        drill::point("export-chosen")?;
        let would_replace = |input: &&Path| {
            lease::lookup_key(input) == lease::lookup_key(&path)
                || (before.is_some() && is_source(input, &path))
        };
        if inputs.iter().any(would_replace) {
            return Err(fsio::invalid("The output cannot replace its source"));
        }
        Ok(Self { path, before })
    }

    pub(super) fn resolve(
        &self,
        suffix: &str,
        reserved: &mut BTreeSet<String>,
    ) -> io::Result<Self> {
        if suffix.is_empty() {
            if !reserved.insert(lease::lookup_key(&self.path)) {
                return Err(fsio::invalid("Duplicate output destination"));
            }
            publication::assert_writable(&self.path)?;
            return Ok(Self {
                path: self.path.clone(),
                before: self.before.clone(),
            });
        }
        self.unused(suffix, reserved)
    }

    /// A file of this name with `suffix`, or with a number where that one is there already.
    fn unused(&self, suffix: &str, reserved: &mut BTreeSet<String>) -> io::Result<Self> {
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| fsio::invalid("Invalid output name"))?;
        for n in 0u32.. {
            let suffix = if n == 0 {
                suffix.to_owned()
            } else {
                format!("{suffix}-{n}")
            };
            let path = self
                .path
                .with_file_name(publication::name_with_suffix(name, &suffix)?);
            match fs::symlink_metadata(&path) {
                Ok(_) => continue,
                Err(error) if fsio::is_missing(&error) => {}
                Err(error) => return Err(error),
            }
            if reserved.insert(lease::lookup_key(&path)) {
                return Ok(Self { path, before: None });
            }
        }
        unreachable!("unbounded conflict counter")
    }

    pub(super) fn publish(
        &self,
        store: &Path,
        output: &Path,
        parts: &[Part],
        check: &dyn Fn() -> io::Result<()>,
    ) -> Result<(Vec<PathBuf>, bool), Failure> {
        let mut reserved = BTreeSet::new();
        let targets = parts
            .iter()
            .map(|part| self.resolve(&part.suffix, &mut reserved))
            .collect::<io::Result<Vec<_>>>()?;
        Self::publish_to(targets, store, output, parts, None, check)
    }

    /// New files of these names in `folder`. A name that is taken gets a number, so nothing is replaced.
    pub(super) fn new_files(folder: &Path, names: &[&str]) -> io::Result<Vec<Self>> {
        let mut reserved = BTreeSet::new();
        let file = |name: &&str| {
            let path = fsio::resolve_destination(&folder.join(name))?;
            Self { path, before: None }.unused("", &mut reserved)
        };
        names.iter().map(file).collect()
    }

    /// Writes each part to its target. Files that came out of `origin` get its mark of the web.
    pub(super) fn publish_to(
        targets: Vec<Self>,
        store: &Path,
        output: &Path,
        parts: &[Part],
        origin: Option<&Path>,
        check: &dyn Fn() -> io::Result<()>,
    ) -> Result<(Vec<PathBuf>, bool), Failure> {
        let mut input = File::open(output)?;
        let mut buffer = vec![0; COPY_BLOCK];
        Self::install(
            store,
            targets,
            CancelUntil::CommitRecord,
            check,
            |entry, i, _| {
                if let Some(origin) = origin {
                    attributes::carry_origin(origin, &entry.temp);
                }
                input.seek(io::SeekFrom::Start(parts[i].offset))?;
                entry.stage(&mut input, parts[i].length, &mut buffer, check)
            },
        )
    }

    /// Stream a single document directly into its guarded staging file. Answers its content as a
    /// `content-v2` fact.
    pub(super) fn write(
        self,
        store: &Path,
        check: &dyn Fn() -> io::Result<()>,
        mut write: impl FnMut(&mut File) -> io::Result<()>,
    ) -> Result<(String, bool), Failure> {
        self.write_document(store, check, |file| write(file).map(|()| false))
            .map(|(content, _, lost)| (content, lost))
    }

    /// The writer learns whether the document is incomplete only at the end of the stream.
    pub(super) fn write_document(
        self,
        store: &Path,
        check: &dyn Fn() -> io::Result<()>,
        mut write: impl FnMut(&mut File) -> io::Result<bool>,
    ) -> Result<(String, PathBuf, bool), Failure> {
        let mut content = None;
        let (mut paths, lost_rights) = Self::install(
            store,
            vec![self.resolve("", &mut BTreeSet::new())?],
            CancelUntil::Replacement,
            check,
            |entry, _, locks| {
                let mut partial = false;
                entry.write(check, |file| {
                    partial = write(file)?;
                    Ok(())
                })?;
                if partial && self.existed() {
                    // The second journal record will name the actual target before promotion.
                    let target = self.resolve(" (incomplete)", &mut BTreeSet::new())?;
                    entry.target = target.path;
                    entry.before = None;
                    entry.approved = None;
                    // Locks can cover more than one name. Never wait on our own slot.
                    drop(locks.take());
                    *locks = Some(lease::lock_destination(&entry.target)?);
                    check_target(&entry.target, store)?;
                }
                content = entry.exported.clone();
                Ok(())
            },
        )?;
        Ok((
            content.ok_or_else(replace::changed)?,
            paths.pop().ok_or_else(replace::changed)?,
            lost_rights,
        ))
    }

    fn install(
        store: &Path,
        targets: Vec<Self>,
        cancel_until: CancelUntil,
        check: &dyn Fn() -> io::Result<()>,
        mut stage: impl FnMut(&mut Entry, usize, &mut Option<lease::DestinationLock>) -> io::Result<()>,
    ) -> Result<(Vec<PathBuf>, bool), Failure> {
        let mut locks = Some(targets_in_order(&targets)?);
        let journal = OwnedScratch::create(&store.join("export-recovery"))?;
        let mut files = Vec::with_capacity(targets.len());
        let result = (|| -> Result<bool, PromotionError> {
            for target in targets {
                check()?;
                check_target(&target.path, store)?;
                files.push(Entry::reserve(target)?);
            }
            record(journal.path(), &files)?;
            for (i, entry) in files.iter_mut().enumerate() {
                stage(entry, i, &mut locks)?;
            }
            record(journal.path(), &files)?;
            promote(&files, journal.path(), cancel_until, check)
        })();
        let lost_rights = matches!(result, Ok(true));
        let result = finish(&files, journal.path(), result);
        if matches!(
            result,
            Err(Failure::Recovery(..) | Failure::Unconfirmed(..))
        ) {
            journal.retain();
        } else {
            close(journal);
        }
        result.map(|paths| (paths, lost_rights))
    }
}

// lease::lock_destinations orders the name slots across processes.
fn targets_in_order(targets: &[Destination]) -> io::Result<lease::DestinationLock> {
    let paths = targets.iter().map(|target| target.path.as_path());
    if paths.clone().any(lease::restoring) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    lease::lock_destinations(paths)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    // Older readers reject unknown fields and would otherwise undo a later export.
    #[serde(default)]
    keep_visible: (),
    target: PathBuf,
    temp: PathBuf,
    backup: PathBuf,
    before: Option<String>,
    device: u64,
    inode: u64,
    staged: Option<String>,
    /// The content of the staged file. `None` in the record of an older version too, which knows neither this nor
    /// `approved`.
    exported: Option<String>,
    /// The choice was lasting, so the replaced file keeps its time and id. A restart always asks for them.
    #[serde(skip)]
    is_strict: bool,
    /// The content of the file the export may replace. `None` where it could not be read as approved.
    approved: Option<String>,
}

/// Whether the file at `path` is the one that had the fact `fact` before it was moved. A move, or connecting
/// its volume again, can give it another number. Under another time its `content` decides.
fn is_moved(path: &Path, fact: Option<&str>, content: Option<&str>) -> io::Result<bool> {
    let found = witness::path_fact(path)?;
    let found = found.as_deref();
    Ok(found == fact
        || witness::same_version(found, fact)
        || (witness::same_length(found, fact) && holds(path, content)))
}

/// Reads the whole file. One that cannot be read, or changes meanwhile, holds something else.
fn holds(path: &Path, content: Option<&str>) -> bool {
    content.is_some_and(|content| witness::holds(path, content).unwrap_or(false))
}

/// The first looks at files whose bytes decide what may be removed.
#[derive(Default)]
struct Looks(HashMap<PathBuf, witness::Look<String>>);

impl Looks {
    fn at(files: &[&Entry]) -> Self {
        let paths = files
            .iter()
            .filter(|file| file.staged.is_some())
            .flat_map(|file| [&file.target, &file.backup]);
        let mut looks: HashMap<_, _> = paths
            .filter_map(|path| {
                #[cfg(test)]
                reach::drills::read(path);
                reach::advanced();
                Some((path.clone(), witness::first_look(path)?))
            })
            .collect();
        // One wait from the last look on serves them all.
        let now = Instant::now();
        looks.values_mut().for_each(|look| look.wait_from(now));
        Self(looks)
    }

    /// As `holds`, after the first look where there was one.
    fn hold(&self, path: &Path, content: Option<&str>) -> bool {
        content.is_some_and(|content| {
            witness::holds_after(self.0.get(path), path, content).unwrap_or(false)
        })
    }
}

/// `files` from the last to the first, in groups that are looked at together. A group is small enough that its
/// bytes are still in memory at the second look.
fn groups(files: &[Entry]) -> Vec<Vec<&Entry>> {
    const MAX_BYTES: u64 = 256 * 1024 * 1024;
    let size = |fact: &Option<String>| {
        fact.as_deref()
            .and_then(witness::size_and_mtime)
            .map_or(0, |(size, _)| size)
    };
    let mut groups: Vec<Vec<&Entry>> = Vec::new();
    let mut bytes = 0;
    for file in files.iter().rev() {
        let added = size(&file.staged) + size(&file.before);
        match groups.last_mut() {
            Some(group) if bytes + added <= MAX_BYTES => {
                bytes += added;
                group.push(file);
            }
            _ => {
                bytes = added;
                groups.push(vec![file]);
            }
        }
    }
    groups
}

fn record(folder: &Path, files: &[Entry]) -> io::Result<()> {
    let bytes = serde_json::to_vec(files)?;
    if bytes.len() as u64 > MAX_PLAN_BYTES {
        return Err(fsio::invalid("Export recovery record is too large"));
    }
    fsio::write_atomic(&folder.join(PLAN), &bytes)
}

pub(super) fn copy_blocks(
    file: &mut File,
    input: &mut File,
    mut left: u64,
    buffer: &mut [u8],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    while left > 0 {
        check()?;
        let n = left.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n])?;
        file.write_all(&buffer[..n])?;
        left -= n as u64;
        #[cfg(test)]
        drill::point("export-block-written")?;
    }
    check()
}

impl Entry {
    fn reserve(target: Destination) -> io::Result<Self> {
        let temp = replace::sibling_temp(&target.path);
        let backup = replace::sibling_temp(&target.path);
        let file = File::create_new(&temp)?;
        let stat = witness::stat(&file)?;
        let chosen = target.before.as_deref();
        Ok(Self {
            keep_visible: (),
            is_strict: chosen
                .and_then(witness::approved_fact)
                .is_some_and(|known| witness::content_fact(known).is_some()),
            // The metadata fact leads each kind of version.
            before: chosen
                .and_then(|chosen| chosen.split(' ').next())
                .map(str::to_owned),
            // Read here where the choice did not, before the export is made, as it can take long.
            approved: chosen.and_then(|chosen| match witness::content_fact(chosen) {
                Some(content) => Some(content.to_owned()),
                None => witness::approved_content(&target.path, chosen)
                    .ok()
                    .flatten(),
            }),
            target: target.path,
            temp,
            backup,
            device: stat.dev,
            inode: stat.ino,
            staged: None,
            exported: None,
        })
    }

    fn owns(&self, stat: &witness::Stat) -> bool {
        self.device == stat.dev && self.inode == stat.ino
    }

    /// Whether the file at `path` is the staged one, also after a move. Without the content the same size, time
    /// and number tell. Another program can write into a file and put these back, so they are no proof for
    /// removing one that the reader can see.
    fn is_export(&self, path: &Path) -> io::Result<bool> {
        self.is_export_after(&Looks::default(), path)
    }

    fn is_export_after(&self, looks: &Looks, path: &Path) -> io::Result<bool> {
        let found = witness::path_fact(path)?;
        if self.exported.is_none() {
            return Ok(found.is_some() && found == self.staged);
        }
        Ok(
            witness::same_length(found.as_deref(), self.staged.as_deref())
                && looks.hold(path, self.exported.as_deref()),
        )
    }

    fn stage(
        &mut self,
        input: &mut File,
        left: u64,
        buffer: &mut [u8],
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        self.write(check, |file| copy_blocks(file, input, left, buffer, check))
    }

    fn write(
        &mut self,
        check: &dyn Fn() -> io::Result<()>,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        fsio::assert_no_symlink(&self.temp)?;
        let mut file = OpenOptions::new().read(true).write(true).open(&self.temp)?;
        let initial = witness::stat(&file)?;
        if initial.dev != self.device || initial.size != 0 || initial.nlink != 1 {
            return Err(replace::changed());
        }
        let content = write(&mut file)
            .and_then(|()| fsio::sync_file(&file))
            .and_then(|()| check())
            .and_then(|()| witness::stat(&file))
            .and_then(|stat| witness::content_of_file_checked(&mut file, stat.size, check));
        let written = witness::stat(&file)?;
        let is_ours = |stat: &witness::Stat| stat.dev == written.dev && stat.nlink == 1;
        let named = witness::path_stat(&self.temp)?;
        if !named.is_some_and(|stat| is_ours(&stat) && stat.ino == written.ino) {
            return Err(replace::changed());
        }
        // Windows can defer the final write timestamp until the write handle closes.
        drop(file);
        let staged = witness::path_stat(&self.temp)?
            .filter(is_ours)
            .ok_or_else(replace::changed)?;
        // FAT on macOS numbers a file anew with its first bytes, for some versions when it is closed.
        self.inode = staged.ino;
        let content = content?;
        if staged.size != written.size
            || (staged.ino != written.ino && !holds(&self.temp, Some(&content)))
        {
            return Err(replace::changed());
        }
        self.staged = Some(staged.fact());
        self.exported = Some(content);
        Ok(())
    }

    fn install(&self, check: &dyn Fn() -> io::Result<()>) -> io::Result<bool> {
        let current = || {
            fsio::assert_no_symlink(&self.target)?;
            fsio::assert_no_symlink(&self.temp)?;
            if witness::path_fact(&self.target)? != self.before
                || witness::path_fact(&self.temp)? != self.staged
                || self.backup.try_exists()?
            {
                return Err(replace::changed());
            }
            Ok(())
        };
        let lost_rights = if self.before.is_some() {
            replace::atomic_replace(
                &self.temp,
                &self.target,
                replace::Target::BackUp(&self.backup, check),
                &mut || {
                    current()?;
                    publication::assert_writable(&self.target)
                },
            )?
            .lost_rights
        } else {
            current()?;
            #[cfg(test)]
            drill::point("export-create")?;
            fsio::move_to_new_checked(&self.temp, &self.target, check)?;
            fsio::sync_install(&self.target)?;
            false
        };
        // A volume that lost the replaced file left no backup. The export is all there is.
        let staged = self.staged.as_deref();
        let before = self.before.as_deref();
        let replaced = witness::path_fact(&self.backup)?;
        if !is_moved(&self.target, staged, self.exported.as_deref())?
            || (self.is_strict && replaced.is_some() && replaced != self.before)
            || (replaced.is_some() && !is_moved(&self.backup, before, self.approved.as_deref())?)
        {
            return Err(replace::changed());
        }
        Ok(lost_rights)
    }

    /// The replaced file, while it is only under a hidden name.
    fn hidden_original(&self) -> Option<(PathBuf, PathBuf)> {
        self.staged.as_ref()?;
        self.before.as_ref()?;
        let there = |path: &Path| matches!(path.try_exists(), Ok(true));
        // Only a staged export stays out of the notice. A file that nothing proves to be ours may be the
        // reader's, also when it was changed since. Naming it removes nothing, so size and time are enough for
        // a record without contents, whatever number its drive has now.
        let staged = || match &self.exported {
            Some(_) => self.is_export(&self.temp),
            None => is_moved(&self.temp, self.staged.as_deref(), None),
        };
        let (before, approved) = (self.before.as_deref(), self.approved.as_deref());
        let hidden = if there(&self.backup) {
            &self.backup
        } else if there(&self.temp)
            && !staged().unwrap_or(false)
            && !is_moved(&self.target, before, approved).unwrap_or(false)
        {
            &self.temp
        } else {
            return None;
        };
        Some((self.target.clone(), hidden.clone()))
    }

    /// Answers whether the export is at its target.
    fn settle(
        &self,
        looks: &Looks,
        committed: bool,
        kept: &mut Vec<Kept>,
        folder: Option<&Path>,
    ) -> io::Result<bool> {
        for path in [&self.temp, &self.target, &self.backup] {
            fsio::assert_no_symlink(path)?;
        }
        let unchanged = |path: &Path, expected: &Option<String>| {
            expected.as_deref().and_then(witness::file_id).is_some()
                && witness::path_fact(path).is_ok_and(|fact| &fact == expected)
        };
        let recovering = folder.is_some();
        // If the staged file never left, a matching target belongs to another program.
        let mut never_left = false;
        // A crash during exchange can leave the displaced original at the staging name.
        if let Some(stat) = witness::path_stat(&self.temp)? {
            // An exchange can put identical bytes from a different file under the staging name.
            let is_staged = if self.staged.is_some() {
                self.is_export(&self.temp)? && (!recovering || unchanged(&self.temp, &self.staged))
            } else {
                self.owns(&stat) && (!recovering || (stat.told_ino() != 0 && stat.size == 0))
            };
            // A move that a crash cut short leaves both names on one file. Without the staged name nothing
            // tells that file from a copy of another program, so in doubt the target stays.
            never_left = is_staged && !fsio::linked(&self.temp, &self.target).unwrap_or(false);
            if is_staged || fsio::linked(&self.temp, &self.backup)? {
                fsio::remove_on_drive(&self.temp)?;
            } else if self.staged.is_none() {
                // Nothing was replaced yet. The file is not proven to be the export's, so it stays.
                return Ok(false);
            } else if recovering
                && self.is_export(&self.temp)?
                && !holds(&self.temp, self.approved.as_deref())
                && self.before.as_ref() != Some(&stat.fact())
            {
                // A remount can change file numbers. Leave an unproved staging file and name it.
                never_left = true;
            } else if self.before.is_some()
                && !self.backup.try_exists()?
                && (self.before.as_ref() == Some(&stat.fact())
                    || holds(&self.temp, self.approved.as_deref())
                    || self.is_export(&self.target)?)
            {
                fsio::move_exclusive(&self.temp, &self.backup)?;
            } else {
                return Err(replace::changed());
            }
        }
        if self.staged.is_none() {
            return Ok(false);
        }
        let installed = !never_left
            && self
                .is_export_after(looks, &self.target)
                .or_else(|error| if recovering { Ok(false) } else { Err(error) })?;
        // Without the replaced file there is nothing to go back to: the export stays. So does one whose bytes
        // nothing proves, and the replaced file comes back beside it.
        let can_undo =
            self.exported.is_some() && (self.before.is_none() || self.backup.try_exists()?);
        let target = &self.target;
        let mut restore = |path: &Path, exported| -> io::Result<()> {
            if fsio::linked(path, target).unwrap_or(false) {
                return fsio::remove_on_drive(path);
            }
            match fsio::move_exclusive(path, target) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let cause = folder.map(|_| KeptCause::FailedSave);
                    let notice =
                        publication::keep_beside(path, target, cause, None, false, folder)?;
                    kept.push(Kept::from_notice(notice, folder, exported));
                    Ok(())
                }
                result => result,
            }
        };
        if !recovering && !committed && installed && can_undo {
            // Verify again after taking the name away, so even a replacement racing this
            // rollback survives. An intervening writer keeps the destination.
            fsio::move_to_missing(&self.target, &self.temp, false)?;
            if self.is_export(&self.temp)? {
                reach::still_wanted()?;
                fs::remove_file(&self.temp)?;
            } else {
                restore(&self.temp, false)?;
            }
        }
        if self.backup.try_exists()? {
            // Entry::write synced the staged bytes. After a restart require both original
            // file identities too, and confirm the installed name before dropping its backup.
            if committed
                && installed
                && looks.hold(&self.backup, self.approved.as_deref())
                && (!recovering
                    || (self.exported.is_some()
                        && fsio::sync_install(target).is_ok()
                        && unchanged(target, &self.staged)
                        && unchanged(&self.backup, &self.before)))
            {
                fsio::remove_on_drive(&self.backup)?;
            } else {
                drill::point("export-restore")?;
                restore(&self.backup, committed && installed)?;
            }
        }
        let flushed = fsio::sync_install(target);
        if !committed || !installed || !kept.is_empty() {
            flushed?;
        }
        Ok(installed)
    }
}

fn promote(
    files: &[Entry],
    folder: &Path,
    cancel_until: CancelUntil,
    check: &dyn Fn() -> io::Result<()>,
) -> Result<bool, PromotionError> {
    let mut lost_rights = false;
    for entry in files {
        drill::point("export-promote")?;
        check()?;
        lost_rights |= entry.install(check)?;
        drill::point("export-installed")?;
    }
    // A streamed document is committed to its single replacement once it starts.
    // A batch can still be cancelled while the individual files are being installed.
    if matches!(cancel_until, CancelUntil::CommitRecord) {
        check()?;
    }
    fsio::write_atomic_checked(&folder.join(COMMIT), b"1").map_err(|error| match error {
        fsio::AtomicWriteError::BeforeReplace(error) => PromotionError::Failed(error),
        fsio::AtomicWriteError::AfterReplace(error) => PromotionError::Unconfirmed(error),
    })?;
    drill::point("export-committed")?;
    Ok(lost_rights)
}

/// The volume that holds the folder of these files now.
fn volume(files: &[Entry]) -> io::Result<Option<u64>> {
    let folder = files.first().and_then(|file| file.target.parent());
    let stat = folder.map(witness::path_stat).transpose()?.flatten();
    Ok(stat.map(|stat| stat.dev))
}

/// The same, when one of the files shows that it is the volume they were written to. The path does not: another
/// drive can be connected under it. Nor does the number of the volume, which one drive can lose and another
/// get. A hidden name is random, so what bears it is ours, and any copy of a target has another number or time.
fn proven_volume(files: &[Entry]) -> io::Result<Option<u64>> {
    let volume = volume(files)?;
    for file in files {
        reach::advanced();
        for hidden in [&file.temp, &file.backup] {
            if witness::path_stat(hidden)?.is_some() {
                return Ok(volume);
            }
        }
        let found = witness::path_fact(&file.target)?;
        // Windows numbers volumes for good, but its FAT gives a moved file another number.
        let is_one = |fact: &Option<String>| {
            found == *fact
                || (cfg!(windows) && witness::renumbered(found.as_deref(), fact.as_deref()))
        };
        if found.is_some() && (is_one(&file.staged) || is_one(&file.before)) {
            return Ok(volume);
        }
    }
    Ok(None)
}

/// Retire the plan durably before removing its commit mark and the rest of the journal.
fn close(journal: OwnedScratch) {
    match retire_plan(journal.path()) {
        Ok(()) => drop(journal),
        Err(_) => journal.retain(),
    }
}

fn retire_plan(folder: &Path) -> io::Result<()> {
    let plan = folder.join(PLAN);
    match fsio::retry_windows(|| fs::remove_file(&plan)) {
        Err(error) if fsio::is_missing(&error) => Ok(()),
        result => result
            .and_then(|()| drill::point("export-plan-removed"))
            .and_then(|()| fsio::sync_dir(folder)),
    }
}

fn committed(folder: &Path) -> io::Result<bool> {
    let path = folder.join(COMMIT);
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(fsio::invalid("Invalid export commit record")),
        Err(error) => return Err(error),
    }
    let mut mark = Vec::new();
    File::open(path)?.take(2).read_to_end(&mut mark)?;
    if mark != b"1" {
        return Err(fsio::invalid("Invalid export commit record"));
    }
    Ok(true)
}

fn finish(
    files: &[Entry],
    folder: &Path,
    result: Result<bool, PromotionError>,
) -> Result<Vec<PathBuf>, Failure> {
    // A visible marker is not yet a durable one. Keep everything needed to
    // recover if that name disappears before the next successful directory sync.
    let result = match result {
        Ok(_) => Ok(()),
        Err(PromotionError::Failed(error)) => Err(error),
        Err(PromotionError::Unconfirmed(error)) => {
            return Err(Failure::Unconfirmed(
                error,
                files.iter().map(|file| file.target.clone()).collect(),
            ));
        }
    };
    // Successful promotion is definitive. A lost acknowledgement needs the marker.
    let committed = result.is_ok()
        || committed(folder).map_err(|error| {
            Failure::Recovery(error, files.iter().map(|f| f.target.clone()).collect())
        })?;
    let mut kept = Vec::new();
    let mut pending = Vec::new();
    // Another program has put its own file where an export was.
    let mut is_replaced = false;
    let proven = proven_volume(files).ok().flatten();
    let replaces = files
        .iter()
        .any(|file| file.staged.is_some() && file.before.is_some());
    // Another drive can hold the same export from before. That one is not ours to undo, and a replaced file can
    // wait on the drive that is gone.
    let is_foreign = proven.is_none()
        && (replaces
            || (!committed
                && files.iter().any(|file| {
                    file.staged.is_some() && file.is_export(&file.target).unwrap_or(true)
                })));
    if !is_foreign {
        for group in groups(files) {
            let looks = Looks::at(&group);
            for file in group {
                match file.settle(&looks, committed, &mut kept, None) {
                    Ok(installed) => is_replaced |= committed && !installed,
                    Err(_) => pending.push(file.target.clone()),
                }
            }
        }
    }
    // A drive that went away meanwhile looks settled too.
    let is_away = || {
        let own = proven.or_else(|| files.first().map(|file| file.device));
        (replaces || !committed || is_replaced) && volume(files).ok().flatten() != own
    };
    if is_foreign || (pending.is_empty() && !files.is_empty() && is_away()) {
        pending.extend(files.iter().map(|file| file.target.clone()));
    }
    if !pending.is_empty() {
        pending.extend(kept.into_iter().map(|item| item.copy));
        return Err(Failure::Recovery(
            result.err().unwrap_or_else(replace::changed),
            pending,
        ));
    }
    if !kept.is_empty() {
        return Err(Failure::Kept(
            result.err().unwrap_or_else(replace::changed),
            kept,
        ));
    }
    if is_replaced {
        return Err(Failure::Failed(replace::changed()));
    }
    if !committed {
        result?;
    }
    Ok(files
        .iter()
        .map(|entry| {
            if let Some(staged) = &entry.staged {
                publication::report_replacement(&entry.target, entry.before.as_deref(), staged);
            }
            entry.target.clone()
        })
        .collect())
}

/// Kept names survive retirement of the rollback plan until the reader is told.
#[derive(Debug, Default)]
pub(crate) struct Recovered {
    pub kept: Vec<Kept>,
    batches: Vec<(PathBuf, kept_notices::ExportBatch)>,
    pub problems: Vec<Problem>,
    /// A record is settled that the reader was told is waiting.
    pub is_wait_over: bool,
}

/// What still waits for a later start.
#[derive(Debug)]
pub(crate) struct Problem {
    pub error: io::Error,
    /// The folder of the record. `None` when none could be read.
    pub record: Option<PathBuf>,
    /// The reader knows it already, or has nothing to know: every file of the export was a new one.
    is_told: bool,
    /// A surviving commit marker has not passed directory sync yet.
    commit_unconfirmed: bool,
    /// The replaced files that are still under a hidden name, each with the name it had.
    pub hidden: Vec<(PathBuf, PathBuf)>,
}

impl Problem {
    /// Where the reader finds the first of the replaced files. The log names all.
    fn notice(&self, strings: &crate::shell::catalog::Strings) -> Option<String> {
        const NAMED: usize = 3;
        let folder = self.hidden.first()?.0.parent()?;
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let mut files: Vec<_> = self
            .hidden
            .iter()
            .take(NAMED)
            .map(|(target, hidden)| format!("{} → {}", name(target), name(hidden)))
            .collect();
        if self.hidden.len() > NAMED {
            files.push("…".to_owned());
        }
        Some(crate::ocr::session::fill(
            strings.text("errors.export.stillHidden"),
            &[
                ("folder", folder.display().to_string()),
                ("files", files.join(", ")),
            ],
        ))
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            record: None,
            is_told: false,
            commit_unconfirmed: false,
            hidden: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExportReceipt {
    folder: PathBuf,
    batch: Option<String>,
    copies: Vec<KeptOriginal>,
}

impl Recovered {
    pub fn messages(
        &self,
        strings: &crate::shell::catalog::Strings,
    ) -> Vec<(String, Option<ExportReceipt>)> {
        let mut notices = Vec::new();
        let mut batches = BTreeMap::new();
        for (folder, batch) in &self.batches {
            let [missing, complete, hidden] = &batch.paths;
            let mut lines = Vec::new();
            if !missing.is_empty() {
                let done = if complete.is_empty() {
                    "0".into()
                } else {
                    complete.join(", ")
                };
                lines.push(crate::ocr::session::fill(
                    strings.text("errors.export.partialBatch"),
                    &[("complete", done), ("missing", missing.join(", "))],
                ));
            }
            lines.extend(hidden.iter().map(|path| {
                crate::ocr::session::fill(
                    strings.text("errors.export.unfinishedFile"),
                    &[("path", path.clone())],
                )
            }));
            let receipt = ExportReceipt {
                folder: folder.clone(),
                batch: Some(batch.receipt.clone()),
                copies: Vec::new(),
            };
            batches.insert(folder, (lines.join("\n"), receipt));
        }
        for file in &self.kept {
            let text = file.notice(strings);
            let Some((folder, copy)) = &file.receipt else {
                notices.push((text, None));
                continue;
            };
            let verified = (copy.cause != KeptCause::Unverified).then(|| copy.clone());
            if let Some((message, receipt)) = batches.get_mut(folder) {
                message.push_str(&format!("\n{text}"));
                receipt.copies.extend(verified);
            } else {
                let receipt = verified.map(|copy| ExportReceipt {
                    folder: folder.clone(),
                    batch: None,
                    copies: vec![copy],
                });
                notices.push((text, receipt));
            }
        }
        notices.extend(
            batches
                .into_values()
                .map(|(text, receipt)| (text, Some(receipt))),
        );
        // The reader's own file is out of sight, so this one comes at every start.
        let mut plain = |text| notices.push((text, None));
        self.problems
            .iter()
            .filter_map(|it| it.notice(strings))
            .for_each(&mut plain);
        if self
            .problems
            .iter()
            .any(|problem| problem.commit_unconfirmed)
        {
            plain(
                strings
                    .text("errors.export.completionUnconfirmed")
                    .to_owned(),
            );
        }
        let is_new = |problem: &Problem| !problem.is_told && problem.hidden.is_empty();
        if self.problems.iter().any(is_new) {
            plain(strings.text("errors.export.restoredOnNextStart").to_owned());
        }
        if self.is_wait_over {
            plain(strings.text("errors.export.settledOnStart").to_owned());
        }
        notices
    }

    /// The reader saw the notices, so a problem comes back only with another reason.
    pub fn told_problems(&self) {
        for problem in self.problems.iter().filter(|problem| !problem.is_told) {
            let record = problem.record.as_ref();
            let Some(folder) = record.filter(|folder| folder.join(PLAN).is_file()) else {
                continue;
            };
            let reason = problem.error.to_string();
            if let Err(error) = fsio::write_atomic(&folder.join(TOLD), reason.as_bytes()) {
                log::warn!(
                    "the next start tells again of {}: {error}",
                    folder.display()
                );
            }
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.batches.extend(other.batches);
        self.kept.extend(other.kept);
        self.problems.extend(other.problems);
        self.is_wait_over |= other.is_wait_over;
    }
}

pub(crate) struct Pending {
    store: PathBuf,
    folder: PathBuf,
    plan: (File, Vec<Entry>),
    reserved: std::sync::Arc<BTreeSet<String>>,
}

/// Read only the journals before restoring tabs. Nothing here resolves a destination.
pub(crate) fn pending<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
) -> (Recovered, BTreeMap<PathBuf, Vec<Pending>>) {
    let mut found = Recovered::default();
    let mut groups = BTreeMap::new();
    for root in roots {
        if let Err(error) = recover_root(root, &mut found, &mut groups) {
            found.problems.push(error.into());
        }
    }
    (found, groups)
}

fn recover_root(
    store: &Path,
    recovered: &mut Recovered,
    groups: &mut BTreeMap<PathBuf, Vec<Pending>>,
) -> io::Result<()> {
    let root = store.join("export-recovery");
    fsio::assert_no_symlink(&root)?;
    let entries = match fs::read_dir(root) {
        Err(error) if fsio::is_missing(&error) => return Ok(()),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_dir() || !name.to_string_lossy().starts_with(scratch::PREFIX) {
            continue;
        }
        let folder = entry.path();
        match read_plan(&folder) {
            Ok(Some((lock, files))) => {
                let path = files.first().map_or(&folder, |f| &f.target);
                let dir = path.parent().unwrap_or(path).to_owned();
                let restores = files
                    .iter()
                    .filter(|f| f.before.is_some() && f.staged.is_some());
                let reserved = lease::reserve_restores(restores.map(|f| f.target.as_path()));
                groups.entry(dir).or_default().push(Pending {
                    store: store.to_owned(),
                    folder,
                    plan: (lock, files),
                    reserved,
                });
            }
            Ok(None) => {}
            Err(error) => report(&mut recovered.problems, folder, error.into()),
        }
    }
    Ok(())
}

fn report(problems: &mut Vec<Problem>, folder: PathBuf, mut problem: Problem) {
    // A record without its owner file is retired. Until then every failure is told.
    if problem.hidden.is_empty()
        && matches!(folder.join(scratch::OWNER_FILE).try_exists(), Ok(false))
    {
        return;
    }
    problem.is_told |=
        fs::read(folder.join(TOLD)).is_ok_and(|told| told == problem.error.to_string().as_bytes());
    problem.record = Some(folder);
    problems.push(problem);
}

pub(crate) fn settle(records: Vec<Pending>, owner: impl Clone + Send + 'static) -> Recovered {
    let mut recovered = Recovered::default();
    let mut silent = false;
    for record in records {
        let folder = record.folder.clone();
        let told = folder.join(TOLD).is_file();
        match recover_one(record, owner.clone(), &mut recovered, &mut silent) {
            Ok(()) => recovered.is_wait_over |= told && matches!(folder.try_exists(), Ok(false)),
            Err(problem) => report(&mut recovered.problems, folder, problem),
        }
    }
    recovered
}

impl ExportReceipt {
    pub(crate) fn same_receipts(&self, other: &Self) -> bool {
        fn ids(receipt: &ExportReceipt) -> Option<BTreeSet<&str>> {
            receipt
                .copies
                .iter()
                .map(KeptOriginal::receipt_id)
                .collect()
        }
        let ours = ids(self);
        self.folder == other.folder
            && self.batch == other.batch
            && (self.batch.is_some() || !self.copies.is_empty())
            && ours.is_some()
            && ours == ids(other)
    }

    pub fn acknowledge(&self) -> io::Result<()> {
        let folder = &self.folder;
        let owner_path = folder.join(scratch::OWNER_FILE);
        let owner = match File::open(&owner_path) {
            Err(error) if fsio::is_missing(&error) => return Ok(()),
            result => result?,
        };
        let marked = kept_notices::dismiss_export(folder, self.batch.as_deref(), &self.copies);
        if matches!(owner_path.try_exists(), Ok(false)) {
            kept_notices::clear_export_dismissals(folder)?;
            let _ = fs::remove_dir(folder);
            return Ok(());
        }
        marked?;
        if owner.try_lock().is_err() {
            return Ok(());
        }
        if !folder.join(PLAN).try_exists()?
            && !folder.join(COMMIT).try_exists()?
            && kept_notices::acknowledge(folder)?
        {
            return remove_record(folder, owner);
        }
        scratch::release(owner);
        Ok(())
    }
}

fn remove_record(folder: &Path, owner: File) -> io::Result<()> {
    fsio::remove_on_drive(&kept_notices::path(folder))?;
    scratch::release(owner);
    // Nothing of the export remains to recover. A late dismissal may still leave a marker.
    let _ = fsio::remove_on_drive(&folder.join(scratch::OWNER_FILE));
    let _ = kept_notices::clear_export_dismissals(folder);
    let _ = fs::remove_dir(folder);
    Ok(())
}

fn read_plan(folder: &Path) -> io::Result<Option<(File, Vec<Entry>)>> {
    let owner = folder.join(scratch::OWNER_FILE);
    let plan = folder.join(PLAN);
    let receipts = kept_notices::path(folder);
    for path in [&owner, &plan, &folder.join(COMMIT), &receipts] {
        fsio::assert_no_symlink(path)?;
    }
    if !owner.is_file() {
        if matches!(owner.try_exists(), Ok(false)) {
            let _ = kept_notices::clear_export_dismissals(folder);
        }
        let _ = fs::remove_dir(folder);
        return Ok(None);
    }
    let Some(lock) = scratch::lock_owner(folder)? else {
        return Ok(None);
    };
    if !plan.try_exists()? {
        return Ok(Some((lock, Vec::new())));
    }
    let input = File::open(plan)?;
    if input.metadata()?.len() > MAX_PLAN_BYTES {
        return Err(fsio::invalid("Export recovery record is too large"));
    }
    let files: Vec<Entry> = serde_json::from_reader(io::BufReader::new(input.take(MAX_PLAN_BYTES)))
        .map_err(io::Error::from)?;
    if files.is_empty() || files.len() > 100_000 {
        return Err(fsio::invalid("Invalid export file count"));
    }
    Ok(Some((lock, files)))
}

fn recover_one(
    pending: Pending,
    owner: impl Send + 'static,
    recovered: &mut Recovered,
    silent: &mut bool,
) -> Result<(), Problem> {
    let folder = pending.folder.as_path();
    let (lock, files) = pending.plan;
    if files.is_empty() {
        fsio::sync_dir(folder)?;
        fsio::remove_on_drive(&folder.join(COMMIT))?;
        fsio::remove_on_drive(&folder.join(TOLD))?;
        kept_notices::acknowledge(folder)?;
        let copies = kept_notices::try_find(folder, None)?;
        let batch = kept_notices::batch(folder)?;
        if !batch.paths[0].is_empty() || !batch.paths[2].is_empty() {
            recovered.batches.push((folder.to_owned(), batch));
        } else if copies.is_empty() {
            remove_record(folder, lock)?;
            return Ok(());
        }
        scratch::release(lock);
        for copy in copies {
            let kept = Kept::from_notice(copy, Some(folder), false);
            recovered.kept.push(kept);
        }
        return Ok(());
    }
    if *silent {
        return Err(io::Error::from(io::ErrorKind::TimedOut).into());
    }
    let Some(drive) = files[0].target.parent().map(Path::to_owned) else {
        return Err(fsio::invalid("Invalid export folder").into());
    };
    // Send notices as each file settles. A later file may never answer.
    let (send, notices) = std::sync::mpsc::channel();
    let record = folder.to_owned();
    let result = reach::while_progressing(&drive, move || {
        let settled = settle_record(&pending.store, &record, &files, send)
            .and_then(|()| kept_notices::acknowledge(&record).map_err(Problem::from));
        let settled = match settled {
            Ok(true) => remove_record(&record, lock).map_err(Problem::from),
            other => {
                scratch::release(lock);
                other.map(drop)
            }
        };
        // A timed-out rename may still finish after the caller stops waiting.
        drop((owner, pending.reserved));
        settled
    });
    let visible = |receipt: &str| {
        !kept_notices::export_dismissed(folder, receipt)
            && !matches!(folder.join(scratch::OWNER_FILE).try_exists(), Ok(false))
    };
    for mut notice in notices.try_iter() {
        notice.kept.retain(|file| {
            file.receipt
                .as_ref()
                .is_none_or(|(_, copy)| copy.receipt_id().is_none_or(visible))
        });
        notice.batches.retain(|(_, batch)| visible(&batch.receipt));
        recovered.extend(notice);
    }
    let Some(settled) = result else {
        *silent = true;
        return Err(io::Error::from(io::ErrorKind::TimedOut).into());
    };
    settled
}

fn settle_record(
    store: &Path,
    folder: &Path,
    files: &[Entry],
    notices: std::sync::mpsc::Sender<Recovered>,
) -> Result<(), Problem> {
    let mut names = BTreeSet::new();
    // Validate the whole record before acting on any path. An output can only have two
    // distinct, app-generated sibling names. A reservation cannot authorize removing a target.
    for file in files {
        reach::advanced();
        reach::still_wanted()?;
        if !names.insert(lease::lookup_key(&file.target))
            || file.staged.as_deref().is_some_and(|fact| {
                !fact.starts_with("file-v2:")
                    || !fact.ends_with(&format!(":{}:{}", file.device, file.inode))
            })
            || file
                .target
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || file.target.parent() != files[0].target.parent()
        {
            return Err(fsio::invalid("Invalid export destination record").into());
        }
        for sibling in [&file.temp, &file.backup] {
            if sibling.parent() != file.target.parent()
                || !sibling
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(replace::is_sibling_temp_name)
                || !names.insert(lease::lookup_key(sibling))
            {
                return Err(fsio::invalid("Invalid export staging record").into());
            }
        }
    }
    let committed = committed(folder)?;
    // The same ordered slots as live exports and Save. Keep them on this thread even
    // when startup stops waiting in the middle of a rename.
    let _locks = lease::lock_destinations(files.iter().map(|file| file.target.as_path()))?;
    let waits = |error: io::Error| Problem {
        is_told: files.iter().all(|file| file.before.is_none()),
        hidden: files.iter().filter_map(Entry::hidden_original).collect(),
        ..error.into()
    };
    // A surviving marker must be durable before settlement can remove originals.
    if committed {
        drill::point("export-commit-sync")
            .and_then(|()| fsio::sync_dir(folder))
            .map_err(|error| Problem {
                is_told: false,
                commit_unconfirmed: true,
                ..waits(error)
            })?;
    }
    let absent = || {
        let target = files[0].target.display();
        let error = format!("no file of the export to {target} is there");
        waits(io::Error::new(io::ErrorKind::NotFound, error))
    };
    // An exclusive move can finish after the receiver has gone. Only a kept
    // file matching its pre-export identity can also establish the volume.
    let receipts = kept_notices::path(folder).try_exists()?;
    let mut previous = Recovered::default();
    let mut found = None;
    for file in files {
        reach::advanced();
        reach::still_wanted()?;
        check_target(&file.target, store).map_err(waits)?;
        if !receipts {
            continue;
        }
        for notice in kept_notices::try_find(folder, Some(&file.target))? {
            let copy = &notice.kept;
            if !matches!(notice.cause, KeptCause::FailedSave | KeptCause::Unverified)
                || copy == &file.temp
                || copy == &file.backup
                || copy.parent() != file.target.parent()
            {
                continue;
            }
            if notice.cause == KeptCause::FailedSave
                && file.before.is_some()
                && witness::path_fact(copy)? == file.before
            {
                found = volume(files)?;
            }
            let exported = committed && file.is_export(&file.target)?;
            let kept = Kept::from_notice(notice, Some(folder), exported);
            previous.kept.push(kept);
        }
    }
    let mut retained = !previous.kept.is_empty();
    let _ = notices.send(previous);
    let proven = proven_volume(files)
        .map_err(waits)?
        .or(found)
        .ok_or_else(absent)?;
    // One file that waits does not hold up the others.
    let mut settled = Ok(());
    let mut batch = kept_notices::ExportBatch::default();
    for group in groups(files) {
        let looks = Looks::at(&group);
        for file in group {
            reach::still_wanted()?;
            reach::advanced();
            let mut recovered = Recovered::default();
            let result = drill::point("export-settle")
                .and_then(|()| file.settle(&looks, committed, &mut recovered.kept, Some(folder)));
            if let Ok(installed) = &result {
                batch.paths[usize::from(*installed)].push(file.target.display().to_string());
                if fs::symlink_metadata(&file.temp).is_ok_and(|m| m.is_file() && m.len() > 0) {
                    batch.paths[2].push(file.temp.display().to_string());
                }
            } else if let Ok(Some(copy)) = kept_notices::pending_link(folder, &file.backup) {
                let notice = KeptOriginal::new(&file.target, copy, KeptCause::Unverified);
                recovered
                    .kept
                    .push(Kept::from_notice(notice, Some(folder), false));
            }
            if !recovered.kept.is_empty() {
                retained = true;
                let _ = notices.send(recovered);
            }
            settled = settled.and(result.map(drop));
        }
    }
    settled.map_err(waits)?;
    // A drive that went away meanwhile looks settled too.
    if volume(files).map_err(waits)? != Some(proven) {
        return Err(absent());
    }
    fsio::remove_on_drive(&folder.join(TOLD))?;
    if files.len() == 1 || (batch.paths[1].is_empty() && batch.paths[2].is_empty() && !retained) {
        batch.paths[0].clear();
    }
    if !batch.paths[0].is_empty() || !batch.paths[2].is_empty() {
        kept_notices::record_batch(folder, &mut batch)?;
        let _ = notices.send(Recovered {
            batches: vec![(folder.to_owned(), batch)],
            ..Default::default()
        });
    } else if receipts && kept_notices::record_batch(folder, &mut Default::default())? {
        fsio::remove_on_drive(&kept_notices::path(folder))?;
    }
    retire_plan(folder)?;
    if committed {
        drill::point("export-plan-flushed")?;
        fs::remove_file(folder.join(COMMIT))?;
        drill::point("export-mark-removed")?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
