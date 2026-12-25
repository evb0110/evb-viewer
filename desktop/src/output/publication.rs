//! A batch is recoverable, not atomic across files. Before the first promotion, record the
//! identities of all staged files and any originals. An interrupted batch rolls back in reverse
//! order. After the commit record, only cleanup remains. Never claim a later writer's bytes: a file is
//! removed only when it holds the recorded content. Size and time can survive a change, and a move can give
//! a file another id on FAT and some shares.
use crate::{
    jobs::scratch::{self, OwnedScratch},
    store::{drill, fsio, guard, lease, publication, replace, witness},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const PLAN: &str = "plan.json";
const COMMIT: &str = "committed";
const MAX_PLAN_BYTES: u64 = 64 * 1024 * 1024;

pub(super) struct Destination {
    path: PathBuf,
    /// The `witness::approval` of the file the export may replace.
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

impl Destination {
    pub fn existed(&self) -> bool {
        self.before.is_some()
    }

    /// Only the exact path returned by the chooser can replace a file. A name that appears
    /// or changes while the engine renders has never been approved for replacement.
    pub fn select(path: &Path, inputs: &[&Path], store: &Path) -> io::Result<Self> {
        let path = fsio::resolve_destination(path)?;
        check_target(&path, store)?;
        if inputs.iter().any(|input| {
            lease::lookup_key(input) == lease::lookup_key(&path) || fsio::same_file(input, &path)
        }) {
            return Err(fsio::invalid("The output cannot replace its source"));
        }
        let before = witness::approval(&path)?;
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

    pub fn publish(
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

    /// Stream a single document directly into its guarded staging file.
    pub fn write(
        self,
        store: &Path,
        check: &dyn Fn() -> io::Result<()>,
        mut write: impl FnMut(&mut File) -> io::Result<()>,
    ) -> Result<(), Failure> {
        publication::assert_writable(&self.path)?;
        Self::install(
            store,
            vec![self],
            CancelUntil::Replacement,
            check,
            |entry, _| entry.write(&mut write),
        )?;
        Ok(())
    }

    fn install(
        store: &Path,
        targets: Vec<Self>,
        cancel_until: CancelUntil,
        check: &dyn Fn() -> io::Result<()>,
        mut stage: impl FnMut(&mut Entry, usize) -> io::Result<()>,
    ) -> Result<Vec<PathBuf>, Failure> {
        let _locks = targets_in_order(&targets);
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
        }
        result
    }
}

// Lock in lookup-key order across windows, including case-insensitive volumes.
fn targets_in_order(targets: &[Destination]) -> Vec<lease::DestinationLock> {
    targets
        .iter()
        .map(|target| lease::lookup_key(&target.path))
        .collect::<BTreeSet<_>>()
        .iter()
        .map(|key| lease::lock_destination(Path::new(key)))
        .collect()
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
    /// The content of the staged file.
    exported: Option<String>,
    /// The content of the file the export may replace. `None` where it could not be read as approved.
    approved: Option<String>,
}

/// Whether a file with the fact `found` can be the one with the fact `fact` after a move.
fn is_moved(found: Option<&str>, fact: Option<&str>) -> bool {
    found == fact || witness::renumbered(found, fact)
}

/// Reads the whole file. One that cannot be read holds something else.
fn holds(path: &Path, content: Option<&str>) -> bool {
    content.is_some_and(|content| {
        fs::metadata(path)
            .and_then(|found| witness::content_of_path(path, found.len()))
            .is_ok_and(|found| found == content)
    })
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
        let before = target.before.as_deref().and_then(witness::approved_fact);
        Ok(Self {
            before: before.map(str::to_owned),
            // Here, before the export is made, as this can read the whole file.
            approved: target.before.as_deref().and_then(|approved| {
                witness::approved_content(&target.path, approved)
                    .ok()
                    .flatten()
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
        self.device == stat.dev
            && self.inode == stat.ino
            && self
                .staged
                .as_ref()
                .is_none_or(|value| *value == stat.fact())
    }

    /// Whether the file at `path` is the staged one, also after a move.
    fn is_export(&self, path: &Path) -> io::Result<bool> {
        let found = witness::path_fact(path)?;
        Ok(is_moved(found.as_deref(), self.staged.as_deref())
            && holds(path, self.exported.as_deref()))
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
        let mut file = OpenOptions::new().write(true).open(&self.temp)?;
        let initial = witness::stat(&file)?;
        if !self.owns(&initial) || initial.size != 0 || initial.nlink != 1 {
            return Err(replace::changed());
        }
        write(&mut file)?;
        fsio::sync_file(&file)?;
        // Windows can defer the final write timestamp until the write handle closes.
        drop(file);
        let staged = witness::path_stat(&self.temp)?.ok_or_else(replace::changed)?;
        if !self.owns(&staged) || staged.nlink != 1 {
            return Err(replace::changed());
        }
        self.staged = Some(staged.fact());
        self.exported = Some(witness::content_of_path(&self.temp, staged.size)?);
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
            fsio::move_to_missing(&self.temp, &self.target, false)?;
            fsio::sync_parent(&self.target);
        }
        for (path, fact) in [(&self.target, &self.staged), (&self.backup, &self.before)] {
            if !is_moved(witness::path_fact(path)?.as_deref(), fact.as_deref()) {
                return Err(replace::changed());
            }
        }
        Ok(())
    }

    fn settle(&self, committed: bool, kept: &mut Vec<Kept>) -> io::Result<()> {
        for path in [&self.temp, &self.target, &self.backup] {
            fsio::assert_no_symlink(path)?;
        }
        // A crash during exchange can leave the displaced original at the staging name.
        if let Some(stat) = witness::path_stat(&self.temp)? {
            if self.owns(&stat)
                || fsio::same_file(&self.temp, &self.backup)
                || self.is_export(&self.temp)?
            {
                fs::remove_file(&self.temp)?;
            } else if self.staged.is_some()
                && self.before.is_some()
                && !self.backup.try_exists()?
                && (self.before.as_ref() == Some(&stat.fact()) || self.is_export(&self.target)?)
            {
                fsio::move_to_missing(&self.temp, &self.backup, false)?;
            } else {
                return Err(replace::changed());
            }
        }
        if self.staged.is_none() {
            return Ok(());
        }
        let installed = self.is_export(&self.target)?;
        if !committed && installed {
            // Verify again after taking the name away, so even a replacement racing this
            // rollback survives. An intervening writer keeps the destination.
            fsio::move_to_missing(&self.target, &self.temp, false)?;
            if self.is_export(&self.temp)? {
                fs::remove_file(&self.temp)?;
            } else {
                restore(&self.temp, &self.target, false, kept)?;
            }
        }
        if self.backup.try_exists()? {
            if committed && installed && holds(&self.backup, self.approved.as_deref()) {
                fs::remove_file(&self.backup)?;
            } else {
                drill::point("export-restore")?;
                restore(&self.backup, &self.target, committed && installed, kept)?;
            }
        }
        fsio::sync_parent(&self.target);
        Ok(())
    }
}

fn restore(path: &Path, target: &Path, exported: bool, kept: &mut Vec<Kept>) -> io::Result<()> {
    if fsio::same_file(path, target) {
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

fn finish(files: &[Entry], folder: &Path, result: io::Result<()>) -> Result<Vec<PathBuf>, Failure> {
    let committed = folder.join(COMMIT).is_file();
    let mut kept = Vec::new();
    let mut pending = Vec::new();
    for file in files.iter().rev() {
        if file.settle(committed, &mut kept).is_err() {
            pending.push(file.target.clone());
        }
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
    if !committed {
        result?;
    }
    Ok(files.iter().map(|entry| entry.target.clone()).collect())
}

/// Only a dead owner's plan can be settled. Do not let the ordinary job sweep remove the only
/// record of a displaced file. An unavailable volume or a sharing violation can wait for restart.
pub(crate) fn recover(store: &Path) -> io::Result<Vec<Kept>> {
    let root = store.join("export-recovery");
    fsio::assert_no_symlink(&root)?;
    let entries = match fs::read_dir(root) {
        Err(error) if fsio::is_missing(&error) => return Ok(Vec::new()),
        result => result?,
    };
    let mut kept = Vec::new();
    let mut problem = None;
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
        if let Err(error) = recover_one(store, &entry.path(), &mut kept) {
            problem = Some(error);
        }
    }
    problem.map_or(Ok(kept), Err)
}

fn recover_one(store: &Path, folder: &Path, kept: &mut Vec<Kept>) -> io::Result<()> {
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
    let input = File::open(&plan)?;
    if input.metadata()?.len() > MAX_PLAN_BYTES {
        return Err(fsio::invalid("Export recovery record is too large"));
    }
    let files: Vec<Entry> =
        serde_json::from_reader(io::BufReader::new(input.take(MAX_PLAN_BYTES)))?;
    let mut names = BTreeSet::new();
    if files.is_empty() || files.len() > 100_000 {
        return Err(fsio::invalid("Invalid export file count"));
    }
    // Validate the whole record before acting on any path. An output can only have two
    // distinct, app-generated sibling names. A reservation cannot authorize removing a target.
    for file in &files {
        check_target(&file.target, store)?;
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
            return Err(fsio::invalid("Invalid export destination record"));
        }
        for sibling in [&file.temp, &file.backup] {
            if sibling.parent() != file.target.parent()
                || !sibling
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(replace::is_sibling_temp_name)
                || !names.insert(lease::lookup_key(sibling))
            {
                return Err(fsio::invalid("Invalid export staging record"));
            }
        }
    }
    let committed = match File::open(folder.join(COMMIT)) {
        Ok(mut marker) => {
            let mut mark = [0; 2];
            if marker.read(&mut mark)? != 1 || mark[0] != b'1' {
                return Err(fsio::invalid("Invalid export commit record"));
            }
            true
        }
        Err(error) if fsio::is_missing(&error) => false,
        Err(error) => return Err(error),
    };
    for file in files.iter().rev() {
        file.settle(committed, kept)?;
    }
    fs::remove_file(folder.join(PLAN))?;
    if committed {
        fs::remove_file(folder.join(COMMIT))?;
    }
    scratch::release(lock);
    fs::remove_file(owner)?;
    fs::remove_dir(folder)
}

#[cfg(test)]
mod tests;
