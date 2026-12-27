//! A batch is recoverable, not atomic across files. Before the first promotion, record the
//! identities of all staged files and any originals. A batch that fails rolls back in reverse
//! order, as long as it holds its targets. After the commit record, only cleanup remains. A later start
//! settles what a dead owner left. Anybody can have written there since, also the same bytes, so a file that
//! the reader can see stays then, and the replaced one goes beside it. Never claim a later writer's bytes: a file is
//! removed only when it holds the recorded content. Size and time can survive a change, and a move can give
//! a file another id on FAT and some shares.
use crate::{
    jobs::scratch::{self, OwnedScratch},
    store::{drill, fsio, gate, guard, lease, publication, reach, replace, witness},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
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
    /// The approval or content of the file the export may replace.
    before: Option<String>,
}

/// How far an export came that is settled now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reached {
    Commit,
    /// It failed, and its owner has held its targets since before the first of its changes.
    Failure,
    /// Its owner ended before the commit, and the targets were free for others since.
    Cut,
}

/// What is at the name of an exported file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Export,
    /// The export surely never got there.
    Unfinished,
    /// The reader or another program can have taken the export away or changed it since.
    Unclear,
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

/// The targets of each record that recovery still has to settle, or leaves to another start because their
/// drive does not answer. The app writes nothing new there: that could end up in the place of a file which
/// the record brings back.
static UNSETTLED: Mutex<BTreeMap<PathBuf, BTreeSet<String>>> = Mutex::new(BTreeMap::new());

fn unsettled() -> MutexGuard<'static, BTreeMap<PathBuf, BTreeSet<String>>> {
    UNSETTLED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A name to compare without asking the drive, unlike `lease::lookup_key`.
fn spelling(path: &Path) -> String {
    // The volume may fold case and accents even on Linux. This comparison never asks it.
    crate::store::folded(&path.to_string_lossy())
}

#[derive(Debug)]
struct Unsettled;

impl std::fmt::Display for Unsettled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an interrupted export to this file is not settled yet")
    }
}

impl std::error::Error for Unsettled {}

pub(super) fn is_unsettled(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Unsettled>())
}

fn assert_settled(target: &Path) -> io::Result<()> {
    let name = spelling(target);
    if unsettled().values().any(|targets| targets.contains(&name)) {
        return Err(io::Error::other(Unsettled));
    }
    Ok(())
}

/// The target at `path` that a record can still put a file back to. Asks the drive only when there are such
/// records, and only for the folder that a link in `path` leads to.
pub(crate) fn unsettled_target(path: &Path) -> Option<PathBuf> {
    if unsettled().is_empty() {
        return None;
    }
    if assert_settled(path).is_err() {
        return Some(path.to_owned());
    }
    let resolved = fsio::resolve_destination(path).ok()?;
    awaits_settling(&resolved).then_some(resolved)
}

/// The same for a path as `unsettled_target` answers it, without asking the drive.
pub(crate) fn awaits_settling(target: &Path) -> bool {
    assert_settled(target).is_err()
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
        // First as it is spelled, because the drive may not answer.
        assert_settled(path)?;
        drill::point("chooser-closed")?;
        let path = fsio::resolve_destination(path)?;
        assert_settled(&path)?;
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
        // A second write can still have the same change time as a recent file.
        // Only a lasting approval lets us postpone reading its bytes until staging.
        let before = match witness::Seen::at_path(&path)? {
            None => None,
            Some(seen) => match seen.lasting() {
                Some(approval) => Some(approval),
                None => witness::file_witness(&path, true)?,
            },
        };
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
        for target in &targets {
            assert_settled(&target.path)?;
        }
        let _locks = lease::lock_destinations(targets.iter().map(|target| target.path.as_path()))?;
        // A failed export can have registered a plan while we were waiting for its locks.
        for target in &targets {
            assert_settled(&target.path)?;
        }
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
            // The plan's own directory was flushed by write_atomic. Make its ancestors durable
            // as well before the first original can move.
            fsio::sync_dir(&store.join("export-recovery"))?;
            fsio::sync_dir(store)?;
            promote(&files, journal.path(), cancel_until, check)
        })();
        let result = finish(&files, journal.path(), result);
        if matches!(result, Err(Failure::Recovery(..))) {
            reserve_targets(journal.path(), &files);
            journal.retain();
        } else {
            close(journal);
        }
        result
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
enum Recovery {
    #[default]
    KeepVisible,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    // 0.2.0 rejects unknown fields. It must never roll back one of our interrupted exports.
    #[serde(default)]
    recovery: Recovery,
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
    fn at(files: &[&Entry], reached: Reached) -> Self {
        // A cut cannot retire the original. Only read a visible file of the
        // expected size for the count, never an unrelated large replacement.
        let paths = files.iter().flat_map(|file| {
            let target = file.exported.is_some()
                && witness::same_length(
                    witness::path_fact(&file.target).ok().flatten().as_deref(),
                    file.staged.as_deref(),
                );
            let backup = reached == Reached::Commit && file.approved.is_some();
            target
                .then_some(&file.target)
                .into_iter()
                .chain(backup.then_some(&file.backup))
        });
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
            recovery: Recovery::KeepVisible,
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

    /// Answers what was at the target. An export that failed is taken away from there.
    fn settle(
        &self,
        looks: &Looks,
        reached: Reached,
        kept: &mut Vec<Kept>,
        journal: Option<&Path>,
    ) -> io::Result<Found> {
        let committed = reached == Reached::Commit;
        for path in [&self.temp, &self.target, &self.backup] {
            fsio::assert_no_symlink(path)?;
        }
        // A file with the same bytes at the target is then another program's.
        let mut never_left = false;
        // A crash during exchange can leave the displaced original at the staging name.
        if let Some(stat) = witness::path_stat(&self.temp)? {
            // A swap leaves the original under the staging name. Even identical exports are
            // distinct files. Resolve that ambiguity before allowing any unlink.
            let matches_stage = if self.staged.is_some() {
                self.is_export(&self.temp)?
            } else {
                self.owns(&stat) && (reached != Reached::Cut || stat.size == 0)
            };
            // Matching length alone does not identify an unrelated file as the
            // original. It only prevents a destructive choice between two matches.
            let may_be_original = reached == Reached::Cut
                && self.before.is_some()
                && self.staged.is_some()
                && !self.backup.try_exists()?
                && (self.before.as_ref() == Some(&stat.fact())
                    || (matches_stage
                        && (self.approved.is_none() || self.approved == self.exported)
                        && witness::same_length(self.before.as_deref(), Some(&stat.fact()))));
            let is_staged = matches_stage && !may_be_original;
            // A move that a crash cut short leaves both names on one file. Without the staged name nothing
            // tells that file from a copy of another program, so in doubt the target stays.
            never_left = is_staged
                && !(stat.nlink > 1 && linked_names(&self.temp, &self.target).unwrap_or(false));
            if is_staged || linked_names(&self.temp, &self.backup)? {
                remove_hidden(&self.temp)?;
            } else if self.staged.is_none() {
                // Nothing was replaced yet. The file is not proven to be the export's, so it stays.
                return Ok(Found::Unfinished);
            } else if self.before.is_some()
                && !self.backup.try_exists()?
                && (may_be_original
                    || self.before.as_ref() == Some(&stat.fact())
                    || holds(&self.temp, self.approved.as_deref())
                    || self.is_export(&self.target)?)
            {
                fsio::move_exclusive(&self.temp, &self.backup)?;
            } else {
                return Err(replace::changed());
            }
        }
        if self.staged.is_none() {
            return Ok(Found::Unfinished);
        }
        let is_cut = reached == Reached::Cut;
        let found = if never_left {
            Found::Unfinished
        } else {
            match self.is_export_after(looks, &self.target) {
                Ok(true) => Found::Export,
                // After a cut this is only for the notice, so nothing waits for it.
                Err(error) if !is_cut => return Err(error),
                _ => Found::Unclear,
            }
        };
        // After a cut the targets were free for others, so what is there stays.
        let installed = !is_cut && found == Found::Export;
        // Without the replaced file there is nothing to go back to: the export stays. So does one whose bytes
        // nothing proves, and the replaced file comes back beside it.
        // A different writer can install the same bytes even while we hold our own locks.
        // On a volume that renumbers or omits IDs we cannot prove ownership, so keep both.
        let ours = |path: &Path| -> io::Result<bool> {
            let id = self.staged.as_deref().and_then(witness::file_id);
            Ok(id.is_some()
                && witness::path_fact(path)?
                    .as_deref()
                    .and_then(witness::file_id)
                    == id)
        };
        let can_undo = self.exported.is_some()
            && (self.before.is_none() || self.backup.try_exists()?)
            && reached == Reached::Failure
            && ours(&self.target)?;
        if !committed && installed && can_undo {
            // Verify again after taking the name away, so even a replacement racing this
            // rollback survives. An intervening writer keeps the destination.
            fsio::move_exclusive(&self.target, &self.temp)?;
            if ours(&self.temp)? && self.is_export(&self.temp)? {
                remove_hidden(&self.temp)?;
            } else {
                restore(&self.temp, &self.target, false, kept, None)?;
            }
        }
        if self.backup.try_exists()? {
            if committed && installed && looks.hold(&self.backup, self.approved.as_deref()) {
                remove_hidden(&self.backup)?;
            } else {
                drill::point("export-restore")?;
                let exported = reached != Reached::Failure && found == Found::Export;
                restore(&self.backup, &self.target, exported, kept, journal)?;
            }
        }
        Ok(found)
    }
}

/// Not from a thread that stayed behind in its drive, and never a directory.
fn remove_hidden(path: &Path) -> io::Result<()> {
    fsio::remove_file_on_drive(path)
}

/// Equal bytes alone cannot prove a previous hard link. The hidden file
/// may be the only copy of an original with its own permissions and metadata.
fn linked_names(source: &Path, other: &Path) -> io::Result<bool> {
    let Some(stat) = witness::path_stat(source)? else {
        return Ok(false);
    };
    Ok(stat.nlink > 1 && stat.told_ino() != 0 && fsio::is_proved_same_file(source, other)?)
}

fn restore(
    path: &Path,
    target: &Path,
    exported: bool,
    kept: &mut Vec<Kept>,
    journal: Option<&Path>,
) -> io::Result<()> {
    if linked_names(path, target)? {
        remove_hidden(path)?;
    } else if let Err(error) = fsio::move_exclusive(path, target) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        let copy = publication::keep_beside(path, target, |copy, linked| {
            reach::still_wanted()?;
            if awaits_settling(copy) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            if let Some(folder) = journal {
                // Name the copy durably before moving the last proof of the original volume.
                let fact = witness::path_fact(path)?.ok_or_else(replace::changed)?;
                let proof = serde_json::to_vec(&(copy, fact))?;
                reach::still_wanted()?;
                fsio::write_atomic(&copy_record(folder, path), &proof)?;
            }
            if linked {
                if !linked_names(path, copy)? {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                fsio::sync_dir(copy.parent().ok_or_else(replace::changed)?)?;
                remove_hidden(path)
            } else {
                fsio::move_exclusive(path, copy)
            }
        })?;
        drill::point("export-kept")?;
        kept.push(Kept {
            target: target.to_owned(),
            copy,
            exported,
        });
    }
    Ok(())
}

fn copy_record(folder: &Path, backup: &Path) -> PathBuf {
    folder.join(format!(
        "kept{}",
        backup.file_name().unwrap().to_string_lossy()
    ))
}

/// A second cut can leave the visible copy as the only evidence of the volume. This record
/// can only identify a file for the notice. It never authorizes a move or a deletion.
fn previous_copies(folder: &Path, files: &[Entry]) -> io::Result<Vec<Kept>> {
    let records = fsio::list(folder)?
        .into_iter()
        .filter(|name| name.starts_with("kept"))
        .collect::<BTreeSet<_>>();
    let mut kept = Vec::new();
    if records.is_empty() {
        return Ok(kept);
    }
    for file in files {
        let record = copy_record(folder, &file.backup);
        if !records.contains(record.file_name().unwrap().to_string_lossy().as_ref())
            || file.backup.try_exists()?
            || file.temp.try_exists()?
        {
            continue;
        }
        fsio::assert_no_symlink(&record)?;
        let (copy, fact): (PathBuf, String) =
            serde_json::from_reader(File::open(record)?.take(128 * 1024))?;
        if copy.parent() != file.target.parent() || copy == file.target {
            return Err(fsio::invalid("Invalid kept export path"));
        }
        fsio::assert_no_symlink(&copy)?;
        if witness::path_fact(&copy)?.as_ref() == Some(&fact) {
            kept.push(Kept {
                target: file.target.clone(),
                copy,
                exported: file.is_export(&file.target).unwrap_or(false),
            });
        }
    }
    Ok(kept)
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

/// Takes the plan out of the record of a settled export, which comes first. A plan without its commit mark would
/// make the next start undo the export, so while another program holds the plan, or its removal is not on the
/// disk yet, the rest of the record waits for that start. So it does when this start has gone on without the
/// drive or the app has ended: nobody would tell the reader what was kept.
fn remove_plan(folder: &Path) -> io::Result<()> {
    let _write = gate::write()?;
    reach::still_wanted()?;
    match fsio::retry_windows(|| fs::remove_file(folder.join(PLAN))) {
        Err(error) if !fsio::is_missing(&error) => Err(error),
        // An earlier try can have removed it without bringing that to the disk.
        _ => fsio::sync_dir(folder),
    }
}

fn close(journal: OwnedScratch) {
    match remove_plan(journal.path()) {
        Ok(()) => drop(journal),
        Err(_) => journal.retain(),
    }
}

/// Whether the record in `folder` has its commit mark. One that cannot be read says nothing: taken for a missing
/// one, it would undo the export.
fn is_committed(folder: &Path) -> io::Result<bool> {
    let mut marker = match File::open(folder.join(COMMIT)) {
        Err(error) if fsio::is_missing(&error) => return Ok(false),
        marker => marker?,
    };
    let mut mark = [0; 2];
    if marker.read(&mut mark)? != 1 || mark[0] != b'1' {
        return Err(fsio::invalid("Invalid export commit record"));
    }
    Ok(true)
}

fn finish(files: &[Entry], folder: &Path, result: io::Result<()>) -> Result<Vec<PathBuf>, Failure> {
    let committed = match is_committed(folder) {
        Ok(committed) => committed,
        // The next start reads it again.
        Err(error) => {
            let targets = files.iter().map(|file| file.target.clone()).collect();
            return Err(Failure::Recovery(result.err().unwrap_or(error), targets));
        }
    };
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
    let reached = if committed {
        Reached::Commit
    } else {
        Reached::Failure
    };
    if !is_foreign {
        for group in groups(files) {
            let looks = Looks::at(&group, reached);
            for file in group {
                match file.settle(&looks, reached, &mut kept, None) {
                    Ok(found) => is_replaced |= committed && found != Found::Export,
                    Err(_) => pending.push(file.target.clone()),
                }
            }
        }
        if let Some(first) = files.first() {
            fsio::sync_parent(&first.target);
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
    pub problems: Vec<Problem>,
    pub stopped: Vec<Stopped>,
    /// A record is settled that the reader was told is waiting.
    pub is_wait_over: bool,
}

/// An export that ended before its commit. The reader is told of all its files at once.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub folder: PathBuf,
    progress: Progress,
    /// The replaced files that are beside their exports now.
    pub kept: Vec<Kept>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    Of {
        finished: usize,
        total: usize,
    },
    Unclear,
    /// The record still waits.
    Unsaid,
}

impl Progress {
    fn of(found: &[Found]) -> Self {
        let finished = found
            .iter()
            .filter(|state| **state == Found::Export)
            .count();
        let total = found.len();
        if found.contains(&Found::Unclear) {
            Self::Unclear
        } else {
            Self::Of { finished, total }
        }
    }
}

impl Stopped {
    pub fn notice(&self, strings: &crate::shell::catalog::Strings) -> String {
        use crate::ocr::session::fill;
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let mut lines = vec![fill(
            strings.text("errors.export.stopped"),
            &[("folder", self.folder.display().to_string())],
        )];
        match self.progress {
            Progress::Of { finished, total } => lines.push(fill(
                strings.text("errors.export.stoppedCount"),
                &[
                    ("finished", finished.to_string()),
                    ("total", total.to_string()),
                ],
            )),
            Progress::Unclear => {
                lines.push(strings.text("errors.export.stoppedUnclear").to_owned());
            }
            Progress::Unsaid => {}
        }
        match &self.kept[..] {
            [] => {}
            [file] => lines.push(fill(
                strings.text("errors.export.stoppedKept"),
                &[("file", name(&file.target)), ("kept", name(&file.copy))],
            )),
            _ => lines.push(strings.text("errors.export.stoppedKeptMany").to_owned()),
        }
        lines.join(" ")
    }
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
    /// Of the record in `folder`, which says whether the reader knows it.
    fn of(self, folder: &Path) -> Self {
        let told = fs::read(folder.join(TOLD)).ok();
        let is_known = told.is_some_and(|told| told == self.error.to_string().as_bytes());
        Self {
            is_told: self.is_told || is_known,
            record: Some(folder.to_owned()),
            ..self
        }
    }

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
    /// Each with the folder of the export, which its notice can show.
    pub fn stopped_notices(
        &self,
        strings: &crate::shell::catalog::Strings,
    ) -> Vec<(String, PathBuf)> {
        let notice = |export: &Stopped| (export.notice(strings), export.folder.clone());
        self.stopped.iter().map(notice).collect()
    }

    /// The others.
    pub fn notices(&self, strings: &crate::shell::catalog::Strings) -> Vec<String> {
        let mut notices: Vec<_> = self.kept.iter().map(|file| file.notice(strings)).collect();
        notices.extend(self.unfinished.iter().map(|path| {
            crate::ocr::session::fill(
                strings.text("errors.export.unfinishedFile"),
                &[("path", path.display().to_string())],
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
        self.problems.extend(other.problems);
        self.stopped.extend(other.stopped);
        self.is_wait_over |= other.is_wait_over;
    }

    /// The folder that holds these records has another name now.
    pub fn follow(&mut self, from: &Path, to: &Path) {
        let mut pending = unsettled();
        let moved: Vec<_> = pending
            .keys()
            .filter(|folder| folder.starts_with(from))
            .cloned()
            .collect();
        for old in moved {
            let new = to.join(old.strip_prefix(from).unwrap());
            if let Some(targets) = pending.remove(&old) {
                pending.insert(new, targets);
            }
        }
        for record in self.problems.iter_mut().filter_map(|p| p.record.as_mut()) {
            if let Ok(inner) = record.strip_prefix(from) {
                *record = to.join(inner);
            }
        }
    }
}

/// The records that a dead owner left under some roots.
#[derive(Default)]
pub(crate) struct Left {
    records: Vec<Record>,
    /// Why some could not be found.
    problems: Vec<Problem>,
}

/// So many files of an export show whether its drive still delivers. They are in one folder. A drive that stops
/// at a later file only costs time: this start waits longer for it, and the record keeps every file.
const WATCHED: usize = 24;

struct Record {
    store: PathBuf,
    folder: PathBuf,
    watched: Vec<PathBuf>,
    all_new: bool,
}

/// Reads only the app's own folders, never the drive of an export. From now on nothing new is written to
/// the targets of these records, until each is settled.
pub(crate) fn left<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Left {
    let mut left = Left::default();
    for root in roots {
        if let Err(error) = left.find(root) {
            left.problems.push(error.into());
        }
    }
    left
}

/// Settles the records under every root. A problem under one does not hold up the others.
pub(crate) fn recover<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Recovered {
    let mut all = Recovered::default();
    left(roots).settle(|recovered| all.extend(recovered));
    all
}

fn reserve_targets(folder: &Path, files: &[Entry]) {
    let targets = files.iter().map(|file| spelling(&file.target)).collect();
    unsettled().insert(folder.to_owned(), targets);
}

impl Left {
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.problems.is_empty()
    }

    fn find(&mut self, store: &Path) -> io::Result<()> {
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
            // One that cannot be read has no target to keep free. Settling it says why.
            let files = plan(&folder).ok();
            if let Some(files) = &files {
                reserve_targets(&folder, files);
            }
            let watched = files
                .iter()
                .flat_map(|files| files.iter())
                .flat_map(|file| [&file.target, &file.temp, &file.backup])
                .take(WATCHED)
                .cloned()
                .collect();
            self.records.push(Record {
                store: store.to_owned(),
                folder,
                watched,
                all_new: files.as_deref().is_some_and(is_all_new),
            });
        }
        Ok(())
    }

    /// Answers for each record by itself, because its drive can stop to answer at any time and the reader must
    /// still be told of the others. A drive that does not answer now is left to another start: nothing asks it
    /// again, so a late answer finds nobody who would act on it. One that stops to answer keeps a thread, which
    /// holds the record and its targets until its last call has ended.
    pub fn settle(self, mut each: impl FnMut(Recovered)) {
        if !self.problems.is_empty() {
            each(Recovered {
                problems: self.problems,
                ..Default::default()
            });
        }
        // All at once, so that they share the time a silent drive costs.
        let firsts = self
            .records
            .iter()
            .filter_map(|record| record.watched.first().cloned());
        reach::silent(firsts);
        for record in self.records {
            each(record.settle());
        }
    }
}

impl Record {
    /// Settles under `reach::work`, which bounds both silent drives and stuck rename/flush steps
    /// (`reach::step`). The worker owns both locks until its last call returns.
    fn settle(self) -> Recovered {
        let Self {
            store,
            folder,
            watched,
            all_new,
        } = self;
        let Some(target) = watched.first().cloned() else {
            return recover_record(&store, &folder, None);
        };
        let record = folder.clone();
        let asked = target.clone();
        let settled = (!reach::is_known_silent(&target))
            .then(|| {
                reach::work(&watched, move || {
                    recover_record(&store, &record, Some(&asked))
                })
            })
            .flatten();
        settled.unwrap_or_else(|| {
            let error = format!("the drive of {} does not answer", target.display());
            let problem = Problem {
                is_told: all_new,
                ..io::Error::new(io::ErrorKind::TimedOut, error).into()
            };
            Recovered {
                problems: vec![problem.of(&folder)],
                ..Default::default()
            }
        })
    }
}

/// No file of the reader waits under a hidden name then.
fn is_all_new(files: &[Entry]) -> bool {
    files.iter().all(|file| file.before.is_none())
}

/// Only a dead owner's plan can be settled. Do not let the ordinary job sweep remove the only
/// record of a displaced file. An unavailable volume or a sharing violation can wait for restart.
fn recover_record(store: &Path, folder: &Path, asked: Option<&Path>) -> Recovered {
    let mut recovered = Recovered::default();
    let was_told = folder.join(TOLD).is_file();
    match recover_one(store, folder, asked, &mut recovered) {
        // A kept original, an unfinished file and an export that stopped have notices of their own.
        Ok(true) => {
            unsettled().remove(folder);
            recovered.is_wait_over = was_told
                && recovered.kept.is_empty()
                && recovered.unfinished.is_empty()
                && recovered.stopped.is_empty();
        }
        Ok(false) => {} // A live or unknown owner still has the plan.
        Err(problem) => recovered.problems.push(problem.of(folder)),
    }
    recovered
}

fn plan(folder: &Path) -> io::Result<Vec<Entry>> {
    let path = folder.join(PLAN);
    fsio::assert_no_symlink(&path)?;
    let input = File::open(path)?;
    if input.metadata()?.len() > MAX_PLAN_BYTES {
        return Err(fsio::invalid("Export recovery record is too large"));
    }
    Ok(serde_json::from_reader(io::BufReader::new(
        input.take(MAX_PLAN_BYTES),
    ))?)
}

fn recover_one(
    store: &Path,
    folder: &Path,
    asked: Option<&Path>,
    recovered: &mut Recovered,
) -> Result<bool, Problem> {
    let owner = folder.join(scratch::OWNER_FILE);
    let plan = folder.join(PLAN);
    for path in [&owner, &plan, &folder.join(COMMIT)] {
        fsio::assert_no_symlink(path)?;
    }
    // Only what is surely not there counts as missing. Anything else at that place stays and is reported.
    let is_there = |path: &Path| match fs::symlink_metadata(path) {
        Err(error) if fsio::is_missing(&error) => Ok(false),
        meta => meta.map(|_| true),
    };
    if !is_there(&owner)? {
        return Ok(false);
    }
    let Some(lock) = scratch::lock_owner(folder)? else {
        return Ok(false);
    };
    // Without a plan it was cut before anything was exported, or after all of it was settled.
    let settled = match drill::point("export-plan").and_then(|()| is_there(&plan)) {
        Ok(true) => settle_record(store, folder, asked, recovered),
        Ok(false) => Ok(()),
        Err(error) => Err(error.into()),
    };
    if let Err(problem) = settled {
        // A record that waits has no owner either.
        scratch::release(lock);
        return Err(problem);
    }
    if let Err(error) = remove_plan(folder) {
        scratch::release(lock);
        log::warn!("the record of a settled export stays: {error}");
        return Ok(false);
    }
    // Only the export's own files belong to us. A stranger in the folder stays.
    let _ = fs::remove_file(folder.join(COMMIT));
    for name in fsio::list(folder).unwrap_or_default() {
        if name
            .strip_prefix("kept")
            .is_some_and(replace::is_sibling_temp_name)
        {
            let _ = fs::remove_file(folder.join(name));
        }
    }
    scratch::release(lock);
    let _ = fs::remove_file(owner);
    let _ = fs::remove_dir(folder);
    Ok(true)
}

/// Settles the files of a record that this process has locked. `asked` is the first file of the plan whose
/// drive this may wait for.
fn settle_record(
    store: &Path,
    folder: &Path,
    asked: Option<&Path>,
    recovered: &mut Recovered,
) -> Result<(), Problem> {
    let files = plan(folder)?;
    let mut names = BTreeSet::new();
    if files.is_empty() || files.len() > 100_000 {
        return Err(fsio::invalid("Invalid export file count").into());
    }
    let folder_of = |path: &Path| path.parent().map(Path::to_owned);
    let own = folder_of(&files[0].target);
    let is_beside = |path: &PathBuf| folder_of(path) == own;
    let mut paths = files
        .iter()
        .flat_map(|file| [&file.target, &file.temp, &file.backup]);
    if !paths.all(is_beside) {
        return Err(fsio::invalid("Invalid export destination record").into());
    }
    // They share one folder, and nothing before this has touched it.
    if asked != Some(files[0].target.as_path()) {
        return Err(fsio::invalid("The export recovery record has changed").into());
    }
    let is_told = is_all_new(&files);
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
        {
            return Err(fsio::invalid("Invalid export destination record").into());
        }
        for sibling in [&file.temp, &file.backup] {
            if !sibling
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(replace::is_sibling_temp_name)
                || !names.insert(lease::lookup_key(sibling))
            {
                return Err(fsio::invalid("Invalid export staging record").into());
            }
        }
    }
    // An earlier Save or export can still have a call under way to one of them, also of a process that has ended
    // for its user. It would hit what this puts back.
    let targets = files.iter().map(|file| file.target.as_path());
    let _locks = lease::lock_destinations(targets).map_err(|error| Problem {
        is_told,
        ..error.into()
    })?;
    #[cfg(test)]
    reach::drills::copy(&files[0].target);
    reach::still_wanted()?;
    let reached = if is_committed(folder)? {
        Reached::Commit
    } else {
        Reached::Cut
    };
    let waits = |error: io::Error| Problem {
        is_told,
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
    let mut kept = previous_copies(folder, &files).map_err(waits)?;
    let proven = if kept.is_empty() {
        proven_volume(&files)
    } else {
        volume(&files)
    }
    .map_err(waits)?
    .ok_or_else(absent)?;
    // One file that waits does not hold up the others.
    let mut settled = Ok(());
    let mut found = Vec::new();
    for group in groups(&files) {
        reach::still_wanted()?;
        let looks = Looks::at(&group, reached);
        for file in group {
            reach::still_wanted()?;
            match drill::point("export-settle")
                .and_then(|()| file.settle(&looks, reached, &mut kept, Some(folder)))
            {
                Ok(state) => {
                    // FAT on macOS can give the first write a new file number before
                    // the plan records the staged bytes. A different file could also
                    // have taken the name. Name what remains, never claim or remove it.
                    if file.staged.is_none()
                        && fs::symlink_metadata(&file.temp)
                            .is_ok_and(|m| m.is_file() && m.len() > 0)
                    {
                        recovered.unfinished.push(file.temp.clone());
                    }
                    found.push(state);
                }
                Err(error) => settled = settled.and(Err(error)),
            }
        }
    }
    let settled = settled
        .and_then(|()| {
            reach::still_wanted()?;
            drill::point("export-directory-sync")?;
            fsio::sync_dir(own.as_deref().expect("absolute target"))
        })
        .map_err(waits)
        .and_then(|()| match volume(&files).map_err(waits)? {
            now if now == Some(proven) => Ok(()),
            // A drive that went away meanwhile looks settled too.
            _ => Err(absent()),
        });
    let is_beside_export = |file: &Kept| reached == Reached::Cut && file.exported;
    let (beside, others) = kept.into_iter().partition(is_beside_export);
    recovered.kept.extend::<Vec<_>>(others);
    let stopped = Stopped {
        folder: own.unwrap_or_default(),
        progress: match reached {
            // How far it came is told once, when nothing of it waits any more.
            Reached::Cut if settled.is_ok() => Progress::of(&found),
            _ => Progress::Unsaid,
        },
        kept: beside,
    };
    if stopped.progress != Progress::Unsaid || !stopped.kept.is_empty() {
        recovered.stopped.push(stopped);
    }
    settled?;
    reach::still_wanted()?;
    fsio::remove(&folder.join(TOLD))?;
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
