//! A batch is recoverable, not atomic across files. Before the first promotion, record the
//! identities of all staged files and any originals. An interrupted batch rolls back in reverse
//! order. After the commit record, only cleanup remains. Never claim a later writer's bytes: a file is
//! removed only when it holds the recorded content. Size and time can survive a change, and a move can give
//! a file another id on FAT and some shares.
use crate::{
    jobs::scratch::{self, OwnedScratch},
    store::{drill, fsio, guard, lease, publication, reach, replace, witness},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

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
}

impl Kept {
    pub fn notice(&self, strings: &crate::shell::catalog::Strings) -> String {
        if self.exported {
            let name = self.copy.file_name().unwrap_or_default();
            return crate::ocr::session::fill(
                strings.text("errors.save.savedOtherKept"),
                &[("fileName", name.to_string_lossy().into_owned())],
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
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

fn check_target(path: &Path, store: &Path) -> io::Result<()> {
    if !path.is_absolute() || guard::reserved_for_output(path, store)? || !super::supported(path) {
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
        if lease::is_held(&path) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "This app is still writing the file",
            ));
        }
        // A file that appears after this look is not approved, so nobody checks it.
        let before = witness::choice(&path)?;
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

    fn resolve(&self, suffix: &str, reserved: &mut BTreeSet<String>) -> io::Result<Self> {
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
    ) -> Result<Vec<PathBuf>, Failure> {
        let mut input = File::open(output)?;
        let mut reserved = BTreeSet::new();
        let targets = parts
            .iter()
            .map(|part| self.resolve(&part.suffix, &mut reserved))
            .collect::<io::Result<Vec<_>>>()?;
        let mut buffer = vec![0; 256 * 1024];
        Self::install(
            store,
            targets,
            CancelUntil::CommitRecord,
            check,
            |entry, i| entry.stage(&mut input, parts[i].length, &mut buffer, check),
        )
    }

    /// Stream a single document directly into its guarded staging file. Answers its content as a
    /// `content-v2` fact.
    pub(super) fn write(
        self,
        store: &Path,
        check: &dyn Fn() -> io::Result<()>,
        mut write: impl FnMut(&mut File) -> io::Result<()>,
    ) -> Result<String, Failure> {
        publication::assert_writable(&self.path)?;
        let mut content = None;
        Self::install(
            store,
            vec![self],
            CancelUntil::Replacement,
            check,
            |entry, _| {
                entry.write(&mut write)?;
                content = entry.exported.clone();
                Ok(())
            },
        )?;
        Ok(content.ok_or_else(replace::changed)?)
    }

    fn install(
        store: &Path,
        targets: Vec<Self>,
        cancel_until: CancelUntil,
        check: &dyn Fn() -> io::Result<()>,
        mut stage: impl FnMut(&mut Entry, usize) -> io::Result<()>,
    ) -> Result<Vec<PathBuf>, Failure> {
        let _locks = targets_in_order(&targets)?;
        let journal = OwnedScratch::create(&store.join("export-recovery"))?;
        let mut files = Vec::with_capacity(targets.len());
        let result = (|| -> io::Result<()> {
            for target in targets {
                check()?;
                check_target(&target.path, store)?;
                files.push(Entry::reserve(target)?);
            }
            record(journal.path(), &files)?;
            for (i, entry) in files.iter_mut().enumerate() {
                stage(entry, i)?;
            }
            record(journal.path(), &files)?;
            promote(&files, journal.path(), cancel_until, check)
        })();
        let result = finish(&files, journal.path(), result);
        if matches!(result, Err(Failure::Recovery(..))) {
            journal.retain();
        } else {
            close(journal);
        }
        result
    }
}

// Lock in lookup-key order across windows, including case-insensitive volumes.
fn targets_in_order(targets: &[Destination]) -> io::Result<lease::DestinationLock> {
    let targets = targets
        .iter()
        .map(|target| (lease::lookup_key(&target.path), &target.path))
        .collect::<BTreeMap<_, _>>();
    lease::lock_destinations(targets.values().map(|path| path.as_path()))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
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
        let paths = files.iter().flat_map(|file| [&file.target, &file.backup]);
        let mut looks: HashMap<_, _> = paths
            .filter_map(|path| Some((path.clone(), witness::first_look(path)?)))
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

impl Entry {
    fn reserve(target: Destination) -> io::Result<Self> {
        let temp = replace::sibling_temp(&target.path);
        let backup = replace::sibling_temp(&target.path);
        let file = File::create_new(&temp)?;
        let stat = witness::stat(&file)?;
        let chosen = target.before.as_deref();
        Ok(Self {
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
            inode: stat.told_ino(),
            staged: None,
            exported: None,
        })
    }

    /// Whether `stat` is the file this entry created or staged, by file id alone: device numbers
    /// can change across restarts, and `0` means the volume gives no reliable identity.
    fn owns(&self, stat: &witness::Stat) -> bool {
        self.inode != 0 && stat.told_ino() == self.inode
    }

    fn is_staged_id(&self, path: &Path) -> io::Result<bool> {
        Ok(witness::path_stat(path)?.is_some_and(|stat| self.owns(&stat)))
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
        mut left: u64,
        buffer: &mut [u8],
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        self.write(|file| {
            while left > 0 {
                check()?;
                let n = left.min(buffer.len() as u64) as usize;
                input.read_exact(&mut buffer[..n])?;
                file.write_all(&buffer[..n])?;
                left -= n as u64;
            }
            Ok(())
        })
    }

    fn write(&mut self, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
        fsio::assert_no_symlink(&self.temp)?;
        let mut file = OpenOptions::new().read(true).write(true).open(&self.temp)?;
        let initial = witness::stat(&file)?;
        if initial.dev != self.device || initial.size != 0 || initial.nlink != 1 {
            return Err(replace::changed());
        }
        let content = write(&mut file)
            .and_then(|()| fsio::sync_file(&file))
            .and_then(|()| witness::stat(&file))
            .and_then(|stat| witness::content_of_file(&mut file, stat.size));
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
        self.inode = staged.told_ino();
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

    fn install(&self) -> io::Result<()> {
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
        if self.before.is_some() {
            replace::atomic_replace(
                &self.temp,
                &self.target,
                replace::Target::BackUp(&self.backup),
                &mut || {
                    current()?;
                    publication::assert_writable(&self.target)
                },
            )?;
        } else {
            current()?;
            fsio::move_to_new(&self.temp, &self.target)?;
            fsio::sync_parent(&self.target);
        }
        // A volume that lost the replaced file left no backup. The export is all there is.
        if !is_moved(
            &self.target,
            self.staged.as_deref(),
            self.exported.as_deref(),
        )? || (witness::path_fact(&self.backup)?.is_some()
            && !is_moved(
                &self.backup,
                self.before.as_deref(),
                self.approved.as_deref(),
            )?)
        {
            return Err(replace::changed());
        }
        Ok(())
    }

    /// The replaced file, while it is only under a hidden name.
    fn hidden_original(&self) -> Option<(PathBuf, PathBuf)> {
        self.staged.as_ref()?;
        self.before.as_ref()?;
        let there = |path: &Path| matches!(path.try_exists(), Ok(true));
        // Only a staged export stays out of the notice. A file that nothing proves to be ours may be the
        // reader's, also when it was changed since. Naming it removes nothing, so size and time are enough for
        // a record without contents, whatever number its drive has now.
        let is_ours = |path: &Path| {
            if self.exported.is_some() {
                self.is_export(path)
            } else {
                is_moved(path, self.staged.as_deref(), None)
            }
        };
        let (before, approved) = (self.before.as_deref(), self.approved.as_deref());
        let hidden = if there(&self.backup) {
            &self.backup
        } else if there(&self.temp)
            && !is_ours(&self.temp).unwrap_or(false)
            && !is_moved(&self.target, before, approved).unwrap_or(false)
        {
            &self.temp
        } else {
            return None;
        };
        Some((self.target.clone(), hidden.clone()))
    }

    /// Answers whether the export is at its target.
    fn settle(&self, looks: &Looks, committed: bool, kept: &mut Vec<Kept>) -> io::Result<bool> {
        for path in [&self.temp, &self.target, &self.backup] {
            fsio::assert_no_symlink(path)?;
            match fs::symlink_metadata(path) {
                Ok(meta) if !meta.is_file() => return Err(replace::changed()),
                Err(error) if !fsio::is_missing(&error) => return Err(error),
                _ => {}
            }
        }
        // A file with the same bytes at the target is then another program's.
        let mut never_left = false;
        // A crash during exchange can leave the displaced original at the staging name.
        if let Some(stat) = witness::path_stat(&self.temp)? {
            let has_original_elsewhere = self.before.is_none() || self.backup.try_exists()?;
            let is_staged = if self.staged.is_some() {
                let same_id = self.owns(&stat)
                    || (stat.told_ino() == 0
                        && self.exported.is_some()
                        && (has_original_elsewhere
                            || (self.approved.is_some() && self.approved != self.exported)));
                same_id && self.is_export(&self.temp)?
            } else {
                self.owns(&stat)
            };
            // A move that a crash cut short leaves both names on one file. Without the staged name nothing
            // tells that file from a copy of another program, so in doubt the target stays.
            never_left = is_staged
                && !(stat.nlink > 1
                    && fsio::is_proved_same_file(&self.temp, &self.target).unwrap_or(false));
            if is_staged || fsio::is_proved_same_file(&self.temp, &self.backup)? {
                reach::still_wanted()?;
                fs::remove_file(&self.temp)?;
            } else if self.staged.is_none() {
                // Nothing was replaced yet. The file is not proven to be the export's, so it stays.
                return Ok(false);
            } else if self.before.is_some()
                && !self.backup.try_exists()?
                && (self.before.as_ref() == Some(&stat.fact())
                    || holds(&self.temp, self.approved.as_deref()))
            {
                fsio::move_to_missing(&self.temp, &self.backup, false)?;
            } else {
                return Err(replace::changed());
            }
        }
        if self.staged.is_none() {
            return Ok(false);
        }
        let installed = !never_left && self.is_export_after(looks, &self.target)?;
        // Without the replaced file there is nothing to go back to: the export stays. So does one whose
        // identity or bytes nothing proves, and the replaced file comes back beside it.
        let can_undo = self.exported.is_some()
            && (self.before.is_none() || self.backup.try_exists()?)
            && self.is_staged_id(&self.target)?;
        if !committed && installed && can_undo {
            // Verify again after taking the name away, so even a replacement racing this
            // rollback survives. An intervening writer keeps the destination.
            fsio::move_to_missing(&self.target, &self.temp, false)?;
            if self.is_staged_id(&self.temp)? && self.is_export(&self.temp)? {
                reach::still_wanted()?;
                fs::remove_file(&self.temp)?;
            } else {
                restore(&self.temp, &self.target, false, kept)?;
            }
        }
        if self.backup.try_exists()? {
            if committed && installed && looks.hold(&self.backup, self.approved.as_deref()) {
                reach::still_wanted()?;
                fs::remove_file(&self.backup)?;
            } else {
                drill::point("export-restore")?;
                restore(&self.backup, &self.target, committed && installed, kept)?;
            }
        }
        fsio::sync_parent(&self.target);
        Ok(installed)
    }
}

fn restore(path: &Path, target: &Path, exported: bool, kept: &mut Vec<Kept>) -> io::Result<()> {
    if fsio::is_proved_same_file(path, target).unwrap_or(false) {
        fs::remove_file(path)?;
    } else if let Err(error) = fsio::move_to_missing(path, target, false) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        kept.push(Kept {
            target: target.to_owned(),
            copy: publication::keep_original_beside(path, target)?,
            exported,
        });
    }
    Ok(())
}

fn promote(
    files: &[Entry],
    folder: &Path,
    cancel_until: CancelUntil,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    for entry in files {
        drill::point("export-promote")?;
        check()?;
        entry.install()?;
        drill::point("export-installed")?;
    }
    // A streamed document is committed to its single replacement once it starts.
    // A batch can still be cancelled while the individual files are being installed.
    if matches!(cancel_until, CancelUntil::CommitRecord) {
        check()?;
    }
    fsio::write_atomic(&folder.join(COMMIT), b"1")?;
    drill::point("export-committed")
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

/// Removes the record of a settled export, the plan first. A plan without its commit mark would make the next
/// start undo the export, so while another program holds the plan, or its removal is not on the disk yet, the
/// rest of the record waits for that start.
fn close(journal: OwnedScratch) {
    let plan = journal.path().join(PLAN);
    let removed = match fsio::retry_windows(|| fs::remove_file(&plan)) {
        Err(error) if fsio::is_missing(&error) => Ok(()),
        result => result.and_then(|()| fsio::sync_dir(journal.path())),
    };
    match removed {
        Ok(()) => drop(journal),
        Err(_) => journal.retain(),
    }
}

fn finish(files: &[Entry], folder: &Path, result: io::Result<()>) -> Result<Vec<PathBuf>, Failure> {
    let committed = folder.join(COMMIT).is_file();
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
                match file.settle(&looks, committed, &mut kept) {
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
    Ok(files.iter().map(|entry| entry.target.clone()).collect())
}

/// What start-up did with the records of interrupted writes. The record of a kept original is gone,
/// so the reader must be told of it now, whatever went wrong with another record.
#[derive(Debug, Default)]
pub(crate) struct Recovered {
    pub kept: Vec<Kept>,
    /// Nonempty files left at reservation names without proof of ownership.
    unfinished: Vec<PathBuf>,
    /// Interrupted batches of new files: destination folder, finished count, total count.
    partial: Vec<(PathBuf, usize, usize)>,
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
            hidden: Vec::new(),
        }
    }
}

impl Recovered {
    pub fn notices(&self, strings: &crate::shell::catalog::Strings) -> Vec<String> {
        let mut notices: Vec<_> = self.kept.iter().map(|file| file.notice(strings)).collect();
        notices.extend(self.unfinished.iter().map(|path| {
            crate::ocr::session::fill(
                strings.text("errors.export.unfinishedFile"),
                &[("path", path.display().to_string())],
            )
        }));
        notices.extend(self.partial.iter().map(|(folder, done, total)| {
            crate::ocr::session::fill(
                strings.text("errors.export.partialBatch"),
                &[
                    ("folder", folder.display().to_string()),
                    ("done", done.to_string()),
                    ("total", total.to_string()),
                ],
            )
        }));
        // The reader's own file is out of sight, so this one comes at every start.
        let hidden = self.problems.iter().filter_map(|it| it.notice(strings));
        notices.extend(hidden);
        let is_new = |problem: &Problem| !problem.is_told && problem.hidden.is_empty();
        if self.problems.iter().any(is_new) {
            notices.push(strings.text("errors.export.restoredOnNextStart").to_owned());
        }
        if self.is_wait_over {
            notices.push(strings.text("errors.export.settledOnStart").to_owned());
        }
        notices
    }

    /// The reader saw the notices, so a problem comes back only with another reason.
    pub fn told(&self) {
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
        self.kept.extend(other.kept);
        self.unfinished.extend(other.unfinished);
        self.partial.extend(other.partial);
        self.problems.extend(other.problems);
        self.is_wait_over |= other.is_wait_over;
    }

    /// The folder that holds these records has another name now.
    pub fn follow(&mut self, from: &Path, to: &Path) {
        for record in self.problems.iter_mut().filter_map(|p| p.record.as_mut()) {
            if let Ok(inner) = record.strip_prefix(from) {
                *record = to.join(inner);
            }
        }
    }
}

struct Pending {
    store: PathBuf,
    folder: PathBuf,
    watched: Vec<PathBuf>,
    target_dir: Option<PathBuf>,
    is_all_new: bool,
}

fn peek_record(folder: &Path) -> Option<(Vec<PathBuf>, Option<PathBuf>, bool)> {
    let plan = folder.join(PLAN);
    fsio::assert_no_symlink(&plan).ok()?;
    let input = File::open(&plan).ok()?;
    if input.metadata().ok()?.len() > MAX_PLAN_BYTES {
        return None;
    }
    let files: Vec<Entry> =
        serde_json::from_reader(io::BufReader::new(input.take(MAX_PLAN_BYTES))).ok()?;
    let first = files.first()?;
    let watched = vec![
        first.target.clone(),
        first.temp.clone(),
        first.backup.clone(),
    ];
    let target_dir = first.target.parent().map(Path::to_owned);
    let is_all_new = files.iter().all(|file| file.before.is_none());
    Some((watched, target_dir, is_all_new))
}

/// Settles the records under every root. A silent or failing drive does not hold up the others.
pub(crate) fn recover<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Recovered {
    let mut recovered = Recovered::default();
    let mut pending = Vec::new();
    for root in roots {
        if let Err(error) = collect_root(root, &mut pending) {
            recovered.problems.push(error.into());
        }
    }
    let firsts = pending
        .iter()
        .filter_map(|item| item.watched.first().cloned());
    let _ = reach::silent(firsts);
    let mut silent_dirs = BTreeSet::new();
    for item in pending {
        let told = fs::read(item.folder.join(TOLD)).ok();
        let is_silent = item.watched.iter().any(|path| reach::is_known_silent(path))
            || item
                .target_dir
                .as_ref()
                .is_some_and(|dir| silent_dirs.contains(dir));
        let outcome = if is_silent {
            None
        } else {
            let (store, folder) = (item.store, item.folder.clone());
            reach::work(&item.watched, move || {
                let mut one = Recovered::default();
                let result = recover_one(&store, &folder, &mut one);
                (one, result)
            })
        };
        match outcome {
            None => {
                if let Some(dir) = item.target_dir {
                    silent_dirs.insert(dir);
                }
                let error = io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "the drive of {} does not answer",
                        item.watched.first().unwrap_or(&item.folder).display()
                    ),
                );
                let is_told = item.is_all_new
                    || told.is_some_and(|told| told == error.to_string().as_bytes());
                recovered.problems.push(Problem {
                    error,
                    record: Some(item.folder),
                    is_told,
                    hidden: Vec::new(),
                });
            }
            Some((one, Ok(()))) => {
                let had_notice =
                    !one.kept.is_empty() || !one.unfinished.is_empty() || !one.partial.is_empty();
                recovered.extend(one);
                recovered.is_wait_over |=
                    told.is_some() && !item.folder.try_exists().unwrap_or(true) && !had_notice;
            }
            Some((one, Err(problem))) => {
                recovered.extend(one);
                recovered.problems.push(Problem {
                    is_told: problem.is_told
                        || told.is_some_and(|told| told == problem.error.to_string().as_bytes()),
                    record: Some(item.folder),
                    ..problem
                });
            }
        }
    }
    recovered
}

/// Only a dead owner's plan can be settled. Do not let the ordinary job sweep remove the only
/// record of a displaced file. An unavailable volume or a sharing violation can wait for restart.
fn collect_root(store: &Path, pending: &mut Vec<Pending>) -> io::Result<()> {
    let root = store.join("export-recovery");
    fsio::assert_no_symlink(&root)?;
    let entries = match fs::read_dir(root) {
        Err(error) if fsio::is_missing(&error) => return Ok(()),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir()
            || !entry
                .file_name()
                .to_string_lossy()
                .starts_with(scratch::PREFIX)
        {
            continue;
        }
        let folder = entry.path();
        let (watched, target_dir, is_all_new) = if folder.join(scratch::OWNER_FILE).is_file() {
            peek_record(&folder).unwrap_or_default()
        } else {
            Default::default()
        };
        pending.push(Pending {
            store: store.to_owned(),
            folder,
            watched,
            target_dir,
            is_all_new,
        });
    }
    Ok(())
}

fn recover_one(store: &Path, folder: &Path, recovered: &mut Recovered) -> Result<(), Problem> {
    let owner = folder.join(scratch::OWNER_FILE);
    let plan = folder.join(PLAN);
    for path in [&owner, &plan, &folder.join(COMMIT)] {
        fsio::assert_no_symlink(path)?;
    }
    if !owner.is_file() || !plan.is_file() {
        return Ok(());
    }
    let Some(lock) = scratch::lock_owner(folder)? else {
        return Ok(());
    };
    let settled = settle_record(store, folder, recovered);
    // A record that waits has no owner either.
    scratch::release(lock);
    settled?;
    reach::still_wanted()?;
    fs::remove_file(owner)?;
    fs::remove_dir(folder)?;
    Ok(())
}

/// Settles the files of a record that this process has locked, and removes the record itself.
fn settle_record(store: &Path, folder: &Path, recovered: &mut Recovered) -> Result<(), Problem> {
    let input = File::open(folder.join(PLAN))?;
    if input.metadata()?.len() > MAX_PLAN_BYTES {
        return Err(fsio::invalid("Export recovery record is too large").into());
    }
    let files: Vec<Entry> = serde_json::from_reader(io::BufReader::new(input.take(MAX_PLAN_BYTES)))
        .map_err(io::Error::from)?;
    let mut names = BTreeSet::new();
    if files.is_empty() || files.len() > 100_000 {
        return Err(fsio::invalid("Invalid export file count").into());
    }
    // Validate the whole record before acting on any path. An output can only have two
    // distinct, app-generated sibling names. A reservation cannot authorize removing a target.
    for file in &files {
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
    let committed = match File::open(folder.join(COMMIT)) {
        Ok(mut marker) => {
            let mut mark = [0; 2];
            if marker.read(&mut mark)? != 1 || mark[0] != b'1' {
                return Err(fsio::invalid("Invalid export commit record").into());
            }
            true
        }
        Err(error) if fsio::is_missing(&error) => false,
        Err(error) => return Err(error.into()),
    };
    let waits = |error: io::Error| Problem {
        is_told: files.iter().all(|file| file.before.is_none()),
        hidden: files.iter().filter_map(Entry::hidden_original).collect(),
        ..error.into()
    };
    let absent = || {
        let error = format!(
            "no file of the export to {} is there",
            files[0].target.display()
        );
        waits(io::Error::new(io::ErrorKind::NotFound, error))
    };
    for file in &files {
        check_target(&file.target, store).map_err(waits)?;
    }
    let proven = proven_volume(&files).map_err(waits)?.ok_or_else(absent)?;
    // One file that waits does not hold up the others.
    let mut settled = Ok(());
    for group in groups(&files) {
        let looks = Looks::at(&group);
        for file in group {
            let result = drill::point("export-settle")
                .and_then(|()| file.settle(&looks, committed, &mut recovered.kept));
            // FAT on macOS can give the first write a new file number before
            // the plan records the staged bytes. A different file could also
            // have taken the name. Name what remains, never claim or remove it.
            if file.staged.is_none()
                && result.is_ok()
                && fs::symlink_metadata(&file.temp).is_ok_and(|m| m.is_file() && m.len() > 0)
            {
                recovered.unfinished.push(file.temp.clone());
            }
            settled = settled.and(result.map(drop));
        }
    }
    settled.map_err(waits)?;
    // A drive that went away meanwhile looks settled too.
    if volume(&files).map_err(waits)? != Some(proven) {
        return Err(absent());
    }
    if !committed && files.len() > 1 && files.iter().all(|file| file.before.is_none()) {
        let dir = files[0]
            .target
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_owned();
        let done = files
            .iter()
            .filter(|file| file.staged.is_some() && file.is_export(&file.target).unwrap_or(false))
            .count();
        recovered.partial.push((dir, done, files.len()));
    }
    reach::still_wanted()?;
    fsio::remove(&folder.join(TOLD))?;
    fs::remove_file(folder.join(PLAN))?;
    if committed {
        fs::remove_file(folder.join(COMMIT))?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
