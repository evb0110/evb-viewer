//! Page operations (M18, section 9.2), after Electron's `runPageMutation` (`pageOpsMainBindings.ts`).
//!
//! One operation is one working revision and one undoable file entry. It is frozen on the UI thread
//! (`begin_pages`) and runs on a worker that holds the document's directory, as a Save does: the
//! unsaved annotation edits are written into a private copy of the current bytes first (Electron's
//! `saveAnnotationsForPageMutation`), the engine edits that copy, the result must reopen with the page
//! count the operation predicts, and the read of its annotations is taken before the store commits it.
//! A failure at any point before the commit leaves the document's bytes, its history and the original
//! untouched (G08). The UI thread then records the entry with its page-identity delta (`finish_pages`):
//! the read becomes the live annotations, and Undo swaps the state before back, so the edits are unsaved
//! again over the bytes that lack them.
//!
//! Extraction writes a new file and leaves the document as it is; its unsaved edits go into the copy.
//!
//! Page numbers: the operation and the map take zero-based pages, the engine's page lists are one-based
//! (`deletePagesAndPruneBookmarks`, `extractPages`, `reorderPages`), and its rotation and crop indices zero-based
//! (`pageRotations`, `pageCrops`, `pageCropRemovals`), as `pageStructure.ts` and `crop.ts` send them.
use super::{
    Error, PilotEdit, Removal, Slot, ensure_directory, kinds, modified_at, protected, store_error,
    write,
};
use crate::{
    engine::{self, Scratch},
    history::{
        annotations::Entity,
        pages::{PageMap, Slot as PageSlot},
    },
    jobs::Stop,
    layout::PageBox,
    store::directory::{Change, DraftsAfter, Mutation, MutationResult, Source},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Physical points cut from each side of the unrotated MediaBox.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margins {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

impl Margins {
    /// `normalizeCropMargins`: finite, not negative.
    pub fn valid(&self) -> bool {
        [self.top, self.bottom, self.left, self.right]
            .iter()
            .all(|side| side.is_finite() && *side >= 0.)
    }
}

/// One page's target visible dimensions (in standard 1/72-inch points, after `/Rotate`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqualizePage {
    pub page_index: u32,
    pub target_width: f64,
    pub target_height: f64,
}

/// Summary counts returned by `PageOp::EqualizeSizes` for the completion toast (D49).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EqualizeOutcome {
    pub resized: u32,
    pub skipped: u32,
    pub skipped_pattern: u32,
}

/// One page operation on the document. Pages are zero-based.
#[derive(Clone, Debug, PartialEq)]
pub enum PageOp {
    /// Turns the pages by 90, 180 or 270 degrees clockwise.
    Rotate {
        pages: Vec<u32>,
        angle: u16,
    },
    Delete {
        pages: Vec<u32>,
    },
    /// Moves the pages together into the slot before original page `insert_at` (the page count for
    /// the end), as a drag in the page list does.
    Move {
        pages: Vec<u32>,
        insert_at: u32,
    },
    /// Inserts the pages of `sources` after the first `after` pages: one PDF as it is, any other files
    /// (images, DjVu, several PDFs) made into one PDF first, in their order (M18 piece 3b).
    Insert {
        after: u32,
        sources: Vec<PathBuf>,
    },
    Crop {
        pages: Vec<u32>,
        margins: Margins,
    },
    RemoveCrop {
        pages: Vec<u32>,
    },
    /// Normalizes page sizes via vector transform only (D49).
    EqualizeSizes {
        pages: Vec<u32>,
        instructions: Vec<EqualizePage>,
    },
}

impl PageOp {
    /// The diagnostic name and the `errors.pageOps` key of its failure.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rotate { .. } => "rotate",
            Self::Delete { .. } => "delete",
            Self::Move { .. } => "reorder",
            Self::Insert { .. } => "insert",
            Self::Crop { .. } => "crop",
            Self::RemoveCrop { .. } => "removeCrop",
            Self::EqualizeSizes { .. } => "equalizeSizes",
        }
    }

    /// The zero-based pages the operation names; an insertion names none.
    pub fn pages(&self) -> &[u32] {
        match self {
            Self::Rotate { pages, .. }
            | Self::Delete { pages }
            | Self::Move { pages, .. }
            | Self::Crop { pages, .. }
            | Self::RemoveCrop { pages }
            | Self::EqualizeSizes { pages, .. } => pages,
            Self::Insert { .. } => &[],
        }
    }
}

/// A page operation frozen on the UI thread; `run` does the work on a worker.
pub struct PageTicket {
    op: PageOp,
    source: PathBuf,
    revision: String,
    document: Arc<Slot>,
    /// The page count the view showed: a different document refuses the operation.
    count: u32,
    deletes: Vec<Removal>,
    written: Vec<Entity>,
    metadata: serde_json::Map<String, Value>,
    pages: Arc<[PageBox]>,
    /// What history names already; the store keeps it with both sides of the new entry.
    kept: BTreeSet<u64>,
    generation: u64,
}

/// A committed operation, waiting for the UI thread to record it.
pub struct Committed {
    after: u64,
    map: PageMap,
    parsed: Vec<Entity>,
    pages: Vec<PageBox>,
    metadata: crate::history::metadata::Metadata,
    equalized: Option<EqualizeOutcome>,
    text_lost: Vec<super::combine::LostText>,
}

pub struct PagesDone {
    generation: u64,
    equalized: Option<EqualizeOutcome>,
    result: Result<Option<Committed>, Error>,
}

/// What one operation did, for the user.
#[derive(Debug, PartialEq, Eq)]
pub enum Paged {
    Done {
        text_lost: Vec<super::combine::LostText>,
        change: super::Committed,
    },
    /// The engine found nothing to change (a crop removal on uncropped pages).
    Unchanged,
    /// D49 page-size equalization finished with explicit resized/skipped counts.
    Equalized {
        changed: bool,
        outcome: EqualizeOutcome,
    },
}

fn one_based(pages: &[u32]) -> Vec<u32> {
    pages.iter().map(|page| page + 1).collect()
}

fn failed(op: &PageOp, error: impl std::fmt::Display) -> Error {
    Error::new(op.name(), error)
}

impl PilotEdit {
    /// Whether an edit may start now: the bytes' annotations are read and no page operation runs.
    pub fn editable(&self) -> bool {
        self.ready() && !self.paging
    }

    /// Holds every edit while a page operation runs: the read of its result replaces the live state.
    pub fn set_paging(&mut self, paging: bool) {
        self.paging = paging;
    }

    /// The page map of the latest change of the bytes, if a page operation or its Undo made it.
    pub fn moved(&self) -> Option<Arc<PageMap>> {
        match &self.moved {
            Some((bytes, super::PageChange::Moved(map, _))) if *bytes == self.bytes => {
                Some(map.clone())
            }
            _ => None,
        }
    }

    /// The file-checkpoint key of the latest page move, so scan review can match Undo/Redo of a
    /// page deletion back to the overrides removed by that checkpoint.
    pub fn moved_checkpoint(&self) -> Option<u64> {
        match &self.moved {
            Some((bytes, super::PageChange::Moved(_, key))) if *bytes == self.bytes => *key,
            _ => None,
        }
    }

    /// Whether the latest change of the bytes is known to keep the page order (for example OCR or
    /// Text Review Apply and their Undo/Redo).
    pub fn same_page_order(&self) -> bool {
        matches!(
            &self.moved,
            Some((bytes, super::PageChange::SameOrder)) if *bytes == self.bytes
        )
    }

    /// Freezes `op` against the byte revision `revision` the view read, whose pages are `pages`.
    pub fn begin_pages(
        &self,
        op: PageOp,
        revision: &str,
        pages: Arc<[PageBox]>,
    ) -> Result<PageTicket, Error> {
        if !self.ready() {
            return Err(failed(
                &op,
                "The document's annotations are still being read",
            ));
        }
        // They name the pages as they are now, and the operation would write without them.
        if self.metadata_waits() {
            return Err(failed(
                &op,
                "Recovered bookmarks, page labels or the opening page wait until this PDF's own can be read",
            ));
        }
        let plan = self.history.pending_plan();
        let (deleted, written): (Vec<Entity>, Vec<Entity>) =
            plan.expected.into_iter().partition(|entity| entity.deleted);
        Ok(PageTicket {
            count: pages.len() as u32,
            op,
            source: self.source.clone(),
            revision: revision.to_owned(),
            document: self.document.clone(),
            deletes: deleted.into_iter().map(Removal::of).collect(),
            written,
            metadata: self
                .history
                .metadata()
                .pending(pages.len() as u32, &self.untitled),
            pages,
            kept: self.history.file_revisions(),
            generation: self.generation,
        })
    }

    /// Records a finished operation on the history the document holds now. Nothing changed it in
    /// between: editing waits while an operation runs.
    pub fn finish_pages(&mut self, done: PagesDone) -> Result<Paged, Error> {
        let Some(committed) = done.result? else {
            return Ok(match done.equalized {
                Some(outcome) => Paged::Equalized {
                    changed: false,
                    outcome,
                },
                None => Paged::Unchanged,
            });
        };
        debug_assert_eq!(
            done.generation, self.generation,
            "an edit ran during a page operation"
        );
        let Committed {
            after,
            map,
            parsed,
            pages,
            metadata,
            equalized,
            text_lost,
        } = committed;
        let map = Arc::new(map);
        let history = Arc::make_mut(&mut self.history);
        let key = history
            .record_pages(
                after,
                (*map).clone(),
                parsed,
                metadata,
                Some(format!("r{after}")),
                &pages,
            )
            // The store holds the new pages already.
            .map_err(|error| {
                Error::new("history", error).with_reason(crate::engine::UserReason::ChangeUncertain)
            })?;
        history.limit_file_bytes(&self.document.revision_bytes.lock().unwrap());
        self.unpublished = true;
        let before = self.content();
        self.generation += 1;
        self.bytes += 1;
        self.moved = Some((self.bytes, super::PageChange::Moved(map, Some(key))));
        Ok(match equalized {
            Some(outcome) => Paged::Equalized {
                changed: true,
                outcome,
            },
            None => Paged::Done {
                text_lost,
                change: super::Committed {
                    before,
                    after: self.content(),
                },
            },
        })
    }

    #[cfg(test)]
    pub fn apply_pages_for_test(&mut self, map: PageMap, parsed: Vec<Entity>) {
        let map = Arc::new(map);
        let after = self.bytes + 2;
        let key = Arc::make_mut(&mut self.history)
            .record_pages(
                after,
                (*map).clone(),
                parsed,
                Default::default(),
                Some(format!("r{after}")),
                &[],
            )
            .unwrap();
        self.unpublished = true;
        self.generation += 1;
        self.bytes += 1;
        self.moved = Some((self.bytes, super::PageChange::Moved(map, Some(key))));
    }
}

impl Removal {
    fn of(entity: Entity) -> Self {
        Self {
            identity: super::Identity {
                name: entity.identity.id,
                page_index: entity.page_index,
            },
            pdf_ref: entity.identity.pdf_ref,
        }
    }
}

/// A read-only operation freezes the same edit plan as Extract. Applying it creates a private
/// PDF and never advances the save frontier or adopts a working revision.
pub struct OutputEdits {
    document: Arc<Slot>,
    deletes: Vec<Removal>,
    written: Vec<Entity>,
    metadata: serde_json::Map<String, Value>,
    pages: Arc<[PageBox]>,
}

impl PilotEdit {
    pub fn output_edits(&self, pages: Arc<[PageBox]>) -> OutputEdits {
        let (deleted, written): (Vec<_>, _) = self
            .history
            .pending_plan()
            .expected
            .into_iter()
            .partition(|entity| entity.deleted);
        OutputEdits {
            document: self.document.clone(),
            deletes: deleted.into_iter().map(Removal::of).collect(),
            written,
            metadata: self
                .history
                .metadata()
                .pending(pages.len() as u32, &self.untitled),
            pages,
        }
    }
}

impl OutputEdits {
    pub fn apply(&self, input: &Path, stop: &Stop) -> Result<(Option<Scratch>, PathBuf), Error> {
        let stopped = || stop.stopped();
        with_edits(
            &self.document,
            input,
            &self.deletes,
            &self.written,
            &self.metadata,
            &self.pages,
            Some(&stopped),
        )
    }
}

/// The current bytes with every unsaved edit in them, read where `input` is: `input` itself when there
/// is none. The private copy lives in the returned scratch.
fn with_edits(
    slot: &Slot,
    input: &Path,
    deletes: &[Removal],
    written: &[Entity],
    metadata: &serde_json::Map<String, Value>,
    pages: &[PageBox],
    stopped: Option<&dyn Fn() -> bool>,
) -> Result<(Option<Scratch>, PathBuf), Error> {
    if deletes.is_empty() && written.is_empty() && metadata.is_empty() {
        return Ok((None, input.to_owned()));
    }
    let (scratch, output, _) = write(
        input,
        deletes,
        written,
        metadata,
        pages,
        Some(slot),
        stopped,
    )?;
    Ok((Some(scratch), output))
}

/// The page boxes of the PDF at `path`, reopened by the engine.
fn page_boxes(path: &Path, stopped: &dyn Fn() -> bool) -> Result<Vec<PageBox>, Error> {
    let sizes = engine::read_page_sizes_cancellable(path, stopped)?;
    Ok(sizes
        .pages
        .iter()
        .map(|page| PageBox {
            view_box: [
                page.x_points,
                page.y_points,
                page.x_points + page.width_points,
                page.y_points + page.height_points,
            ],
            rotation: crate::layout::quarter(page.rotation),
            user_unit: page.user_unit,
        })
        .collect())
}

/// The page count of the PDF at `path`, reopened by the engine.
fn page_count(path: &Path, stopped: &dyn Fn() -> bool) -> Result<u32, Error> {
    Ok(engine::read_page_sizes_cancellable(path, stopped)?.page_count)
}

/// The engine jobs of `op` on a `count`-page document, its inputs after the edited one, and its map.
/// `insert`: the PDF an insertion takes its pages from.
fn jobs(
    op: &PageOp,
    count: u32,
    insert: Option<&Path>,
    stopped: &dyn Fn() -> bool,
) -> Result<(Vec<Value>, Vec<PathBuf>, PageMap), Error> {
    let structure = |operation: &str, pages: Vec<u32>| json!({"kind": "pdf-operation", "options": {"operation": operation, "pages": pages}});
    let mutation = |payload: Value| {
        let mut payload = payload;
        payload["modifiedAt"] = modified_at().into();
        json!({"kind": "pdf-operation", "options": {
            "operation": "saveMutationsReported", "afterPage": 0, "payload": payload}})
    };
    let map_error = |error| failed(op, error);
    let batch_size = super::kinds::limits::PAGE_GEOMETRY_MUTATIONS.max(1);
    Ok(match op {
        PageOp::Rotate { pages, angle } => {
            if ![90, 180, 270].contains(angle) {
                return Err(failed(op, "Invalid rotation"));
            }
            let map = PageMap::touch(count, pages).map_err(map_error)?;
            let batched: Vec<Value> = pages
                .chunks(batch_size)
                .map(|chunk| {
                    let rotations: Vec<Value> = chunk
                        .iter()
                        .map(|page| json!({"pageIndex": page, "angle": angle}))
                        .collect();
                    mutation(json!({"pageRotations": rotations}))
                })
                .collect();
            (batched, Vec::new(), map)
        }
        PageOp::Crop { pages, margins } => {
            if !margins.valid() {
                return Err(failed(op, "Invalid crop margins"));
            }
            let map = PageMap::touch(count, pages).map_err(map_error)?;
            let batched: Vec<Value> = pages
                .chunks(batch_size)
                .map(|chunk| {
                    let crops: Vec<Value> = chunk
                        .iter()
                        .map(|page| {
                            json!({"pageIndex": page, "top": margins.top, "bottom": margins.bottom,
                                "left": margins.left, "right": margins.right, "physical": true})
                        })
                        .collect();
                    mutation(json!({"pageCrops": crops}))
                })
                .collect();
            (batched, Vec::new(), map)
        }
        PageOp::RemoveCrop { pages } => {
            let map = PageMap::touch(count, pages).map_err(map_error)?;
            let batched: Vec<Value> = pages
                .chunks(batch_size)
                .map(|chunk| mutation(json!({"pageCropRemovals": chunk})))
                .collect();
            (batched, Vec::new(), map)
        }
        PageOp::Delete { pages } => {
            let map = PageMap::delete(count, pages).map_err(map_error)?;
            (
                vec![structure("deletePagesAndPruneBookmarks", one_based(pages))],
                Vec::new(),
                map,
            )
        }
        PageOp::Move { pages, insert_at } => {
            let map = PageMap::move_pages(count, pages, *insert_at).map_err(map_error)?;
            let order = map
                .slots()
                .iter()
                .map(|slot| match slot {
                    PageSlot::From(page) => page + 1,
                    PageSlot::Inserted => unreachable!("a move inserts nothing"),
                })
                .collect();
            (vec![structure("reorderPages", order)], Vec::new(), map)
        }
        PageOp::Insert { after, .. } => {
            let source = insert.expect("an insertion has its source PDF");
            let inserted = page_count(source, stopped)?;
            let map = PageMap::insert(count, *after, inserted).map_err(map_error)?;
            let job = json!({"kind": "pdf-operation",
                "options": {"operation": "insertPages", "afterPage": after}});
            (vec![job], vec![source.to_owned()], map)
        }
        PageOp::EqualizeSizes {
            pages,
            instructions,
        } => {
            if instructions.is_empty()
                || instructions.iter().any(|item| {
                    !item.target_width.is_finite()
                        || !item.target_height.is_finite()
                        || item.target_width <= 0.
                        || item.target_height <= 0.
                })
            {
                return Err(failed(op, "Invalid page size equalization instructions"));
            }
            let map = PageMap::touch(count, pages).map_err(map_error)?;
            let items: Vec<Value> = instructions
                .iter()
                .map(|item| {
                    json!({
                        "pageIndex": item.page_index,
                        "targetWidth": item.target_width,
                        "targetHeight": item.target_height,
                    })
                })
                .collect();
            let job = json!({
                "kind": "pdf-operation",
                "options": {
                    "operation": "equalizePageSizes",
                    "payload": { "pages": items },
                }
            });
            (vec![job], Vec::new(), map)
        }
    })
}

/// Where a page-operation attempt failed, so `corrupt-xref` triggers one repair before
/// operation failures are wrapped under `op.name()` while prepare/revision errors keep their own code.
#[derive(Debug, PartialEq)]
enum AttemptError {
    Prepare(Error),
    Operation(Error),
}

impl AttemptError {
    fn is_corrupt_xref(&self) -> bool {
        let error = match self {
            Self::Prepare(error) | Self::Operation(error) => error,
        };
        error.code == "corrupt-xref"
    }

    fn into_error(self, op: &PageOp) -> Error {
        match self {
            Self::Prepare(error) => error,
            Self::Operation(error) if matches!(error.code.as_str(), "cancelled" | "revision") => {
                error
            }
            Self::Operation(error) => failed(op, error),
        }
    }
}

/// Runs `attempt` on `input`. On `corrupt-xref`, repairs `input` once and retries `attempt` once
/// on the repaired copy; a second failure is returned without another repair.
fn run_with_xref_repair<T, R>(
    input: &Path,
    stopped: &dyn Fn() -> bool,
    mut repair: impl FnMut(&Path) -> Result<R, Error>,
    repaired_path: impl Fn(&R) -> &Path,
    mut attempt: impl FnMut(&Path, bool) -> Result<T, AttemptError>,
) -> Result<(T, Option<R>), AttemptError> {
    match attempt(input, false) {
        Ok(ran) => Ok((ran, None)),
        Err(error) if error.is_corrupt_xref() => {
            if stopped() {
                return Err(AttemptError::Operation(Error::new(
                    "cancelled",
                    "Cancelled",
                )));
            }
            let repaired = repair(input).map_err(|repair_error| match error {
                AttemptError::Prepare(_) => AttemptError::Prepare(repair_error),
                AttemptError::Operation(_) => AttemptError::Operation(repair_error),
            })?;
            if stopped() {
                return Err(AttemptError::Operation(Error::new(
                    "cancelled",
                    "Cancelled",
                )));
            }
            let ran = attempt(repaired_path(&repaired), true)?;
            Ok((ran, Some(repaired)))
        }
        Err(error) => Err(error),
    }
}

impl PageTicket {
    /// Runs the operation and commits its result as the working revision. Runs on a worker, holding
    /// the document's directory.
    #[cfg(test)]
    pub fn run(self) -> PagesDone {
        let never = AtomicBool::new(false);
        self.run_cancellable(&never, |_, _| {})
    }

    /// Runs the operation with live progress reporting and cancellation support.
    pub fn run_cancellable(
        self,
        cancelled: &AtomicBool,
        on_progress: impl FnMut(u32, u32),
    ) -> PagesDone {
        let generation = self.generation;
        match self.commit(cancelled, on_progress) {
            Ok((committed, equalized)) => PagesDone {
                generation,
                equalized,
                result: Ok(committed),
            },
            Err(error) => PagesDone {
                generation,
                equalized: None,
                result: Err(error),
            },
        }
    }

    fn commit(
        self,
        cancelled: &AtomicBool,
        mut on_progress: impl FnMut(u32, u32),
    ) -> Result<(Option<Committed>, Option<EqualizeOutcome>), Error> {
        let Self {
            op,
            source,
            revision,
            document,
            count,
            deletes,
            written,
            metadata,
            pages,
            mut kept,
            ..
        } = self;
        let stopped = || cancelled.load(Ordering::Relaxed);
        let cancel = || Error::new("cancelled", "Cancelled");
        if stopped() {
            return Err(cancel());
        }
        let mut slot = document.directory.lock().unwrap();
        crate::store::drill::delay_at("page-operation");
        let directory = ensure_directory(&mut slot, &document, &source, &revision)?;
        let expected = directory.state().current.map(|current| current.id);
        let input = document.base(directory)?;
        // Check the page count before preparing insertion inputs, unless a damaged xref refuses
        // even the page-count read (handled by the single repair below).
        let input_verified = match page_count(&input.path, &stopped) {
            Ok(actual) if actual != count => {
                return Err(Error::new(
                    "revision",
                    "The document changed. Nothing was changed.",
                ));
            }
            Ok(_) => true,
            Err(error) if error.code == "corrupt-xref" => false,
            Err(error) => return Err(error),
        };
        // Images and several files become one PDF first, on this worker (`prepareInsertionSourcePdf`).
        // Keep this outside the `corrupt-xref` retry so a damaged insertion source never repairs
        // the open document.
        let insertion = match &op {
            PageOp::Insert { sources, .. } => {
                if stopped() {
                    return Err(cancel());
                }
                Some(super::combine::one_pdf(sources).map_err(|error| failed(&op, error))?)
            }
            _ => None,
        };
        if stopped() {
            return Err(cancel());
        }
        let text_lost = insertion
            .as_ref()
            .map(|(_, _, lost)| lost.clone())
            .unwrap_or_default();
        let (batched_jobs, extra, map) = jobs(
            &op,
            count,
            insertion.as_ref().map(|(_, path, _)| path.as_path()),
            &stopped,
        )?;
        let batch_count = batched_jobs.len() as u64;
        let ((step_scratch, current, last_report), repaired) = run_with_xref_repair(
            &input.path,
            &stopped,
            |path| {
                input.check()?;
                protected::repaired_copy(path, Some(count as usize), &stopped)
            },
            |repaired| repaired.path.as_path(),
            |source_pdf, from_repair| {
                let (edited, base) = with_edits(
                    &document,
                    source_pdf,
                    &deletes,
                    &written,
                    &metadata,
                    &pages,
                    Some(&stopped),
                )
                .map_err(AttemptError::Prepare)?;
                // `repaired_copy` already validated the repaired copy's page count; when edits were
                // appended or the original count read hit `corrupt-xref`, verify `base` here.
                let already_verified = edited.is_none() && (from_repair || input_verified);
                if !already_verified
                    && page_count(&base, &stopped).map_err(AttemptError::Prepare)? != count
                {
                    return Err(AttemptError::Prepare(Error::new(
                        "revision",
                        "The document changed. Nothing was changed.",
                    )));
                }
                let mut current = base;
                let mut step_scratch = None;
                let mut last_report = Value::Null;
                for (index, step) in batched_jobs.iter().enumerate() {
                    let inputs: Vec<&Path> = std::iter::once(current.as_path())
                        .chain(extra.iter().map(PathBuf::as_path))
                        .collect();
                    let scratch = Scratch::create().map_err(|e| AttemptError::Prepare(e.into()))?;
                    let result = engine::run_cancellable(
                        &inputs,
                        &scratch,
                        step.clone(),
                        &stopped,
                        |done, total| {
                            if batch_count == 1 || total == 0 {
                                on_progress(done, total);
                            } else {
                                let fraction =
                                    10_000 * u64::from(done.min(total)) / u64::from(total);
                                let overall = (10_000 * index as u64 + fraction) / batch_count;
                                on_progress(overall as u32, 10_000);
                            }
                        },
                    )
                    .map_err(AttemptError::Operation)?;
                    if result.output.is_some() || matches!(op, PageOp::EqualizeSizes { .. }) {
                        last_report = result.report;
                    }
                    if let Some(next_output) = result.output {
                        current = next_output;
                        step_scratch = Some(scratch);
                    }
                }
                Ok((step_scratch, current, last_report))
            },
        )
        .map_err(|error| error.into_error(&op))?;
        let equalized = matches!(op, PageOp::EqualizeSizes { .. }).then(|| {
            let data = &last_report["data"];
            let resized = data["modifiedPages"].as_u64().unwrap_or(0) as u32;
            let skipped = data["skippedPages"]
                .as_u64()
                .map(|v| v as u32)
                .unwrap_or_else(|| count.saturating_sub(resized));
            let skipped_pattern = data["skippedPatternPages"].as_u64().unwrap_or(0) as u32;
            EqualizeOutcome {
                resized,
                skipped,
                skipped_pattern,
            }
        });
        let Some(_keep_scratch) = step_scratch else {
            return Ok((None, equalized));
        };
        let output = current;
        // The result must reopen with the pages the operation predicts.
        let predicted = map.next_count();
        // One read after the other: each is its own engine process with the whole worker budget.
        let next_pages = page_boxes(&output, &stopped)?;
        if last_report["pageCount"].as_u64() != Some(u64::from(predicted))
            || next_pages.len() as u32 != predicted
        {
            return Err(failed(&op, "The edited PDF did not reopen as expected"));
        }
        let parsed = kinds::read_cancellable(&output, &stopped)?;
        let read_metadata = super::metadata::read_cancellable(&output, predicted, &stopped)?;
        input.check()?;
        drop(input);
        let destination = directory.state().destination;
        let protection = match (&repaired, &destination) {
            (Some(repaired), Some(_)) => {
                protected::original_protection(&repaired.path, repaired.pages_missing, &stopped)?
            }
            _ => protected::OriginalProtection::None,
        };
        let mutation = Mutation {
            change: Change::Rewrite {
                source: Source::Path(&output),
                imported: false,
                open_only: false,
                destination: None,
            },
            // Every edit is in the new bytes; a note being written stops a page operation earlier.
            drafts: DraftsAfter::Clear,
            // Page numbers and geometry change: search and selection read the text afresh.
            inherit_text_identity: false,
        };
        // A cancel that arrived after the engine finished still leaves the document as it was.
        if stopped() {
            return Err(cancel());
        }
        if let Some(destination) = &destination {
            protected::apply_original_protection(directory, Path::new(destination), protection)
                .map_err(store_error)?;
        }
        match directory.mutate(expected, mutation).map_err(store_error)? {
            MutationResult::Committed(committed) => {
                kept.extend([expected.unwrap_or(1), committed.id]);
                document.keep_revisions(directory, kept);
                Ok((
                    Some(Committed {
                        after: committed.id,
                        map,
                        parsed,
                        pages: next_pages,
                        metadata: read_metadata,
                        equalized,
                        text_lost,
                    }),
                    equalized,
                ))
            }
            MutationResult::Stale { .. } | MutationResult::Conflict => Err(Error::new(
                "revision",
                "The document changed. Nothing was changed.",
            )),
        }
    }
}

/// The name Extract proposes: `name (1-3,5).pdf`, after `formatPageRange`.
pub fn extract_name(document: &Path, pages: &[u32]) -> String {
    let stem = document
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let mut sorted = one_based(pages);
    sorted.sort_unstable();
    sorted.dedup();
    let mut runs: Vec<String> = Vec::new();
    let mut index = 0;
    while index < sorted.len() {
        let start = sorted[index];
        let mut end = start;
        while index + 1 < sorted.len() && sorted[index + 1] == end + 1 {
            index += 1;
            end = sorted[index];
        }
        runs.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        index += 1;
    }
    let ranges = runs.join(",");
    let candidate = format!("{stem} ({ranges}).pdf");
    let max_bytes = crate::store::publication::MAX_PATH_COMPONENT_BYTES;
    if candidate.len() <= max_bytes {
        return candidate;
    }
    // Keep the `.pdf` extension and stay within the 255-byte filesystem component limit.
    let summary = if sorted.len() > 1 {
        format!(
            "{}-{} ({} pages)",
            sorted[0],
            sorted[sorted.len() - 1],
            sorted.len()
        )
    } else {
        ranges
    };
    let suffix = format!(" ({summary}).pdf");
    if suffix.len() >= max_bytes {
        let fallback = format!("extract ({} pages).pdf", sorted.len());
        return format!("{}.pdf", truncate_utf8(&fallback, max_bytes - 4));
    }
    let stem_budget = max_bytes - suffix.len();
    let trimmed_stem = truncate_utf8(&stem, stem_budget).trim_end();
    if trimmed_stem.is_empty() {
        format!("document{suffix}")
    } else {
        format!("{trimmed_stem}{suffix}")
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extract_name_lists_runs_and_the_modified_date_is_a_pdf_date() {
        assert_eq!(
            extract_name(Path::new("/home/example/book.pdf"), &[4, 0, 1, 2, 6]),
            "book (1-3,5,7).pdf"
        );
        let many_odd: Vec<u32> = (0..200).map(|i| i * 2).collect();
        let long_stem = "Документ_".repeat(30);
        let clamped = extract_name(Path::new(&format!("/tmp/{long_stem}.pdf")), &many_odd);
        assert!(
            clamped.len() <= crate::store::publication::MAX_PATH_COMPONENT_BYTES,
            "extract_name exceeded 255 bytes: {}",
            clamped.len()
        );
        assert!(clamped.ends_with(".pdf"), "{clamped}");
        let date = modified_at();
        assert!(
            date.starts_with("D:") && date.ends_with('Z') && date.len() == 17,
            "{date}"
        );
    }

    #[test]
    fn rotate_crop_and_remove_crop_split_into_10k_page_batches() {
        let pages: Vec<u32> = (0..10_001).collect();
        let (rotate_jobs, _, _) = jobs(
            &PageOp::Rotate {
                pages: pages.clone(),
                angle: 90,
            },
            10_001,
            None,
            &|| false,
        )
        .unwrap();
        assert_eq!(rotate_jobs.len(), 2);
        assert_eq!(
            rotate_jobs[0]["options"]["payload"]["pageRotations"]
                .as_array()
                .unwrap()
                .len(),
            10_000
        );
        assert_eq!(
            rotate_jobs[1]["options"]["payload"]["pageRotations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let margins = Margins {
            top: 0.1,
            bottom: 0.1,
            left: 0.1,
            right: 0.1,
        };
        let (crop_jobs, _, _) = jobs(
            &PageOp::Crop {
                pages: pages.clone(),
                margins,
            },
            10_001,
            None,
            &|| false,
        )
        .unwrap();
        assert_eq!(crop_jobs.len(), 2);
        assert_eq!(
            crop_jobs[0]["options"]["payload"]["pageCrops"]
                .as_array()
                .unwrap()
                .len(),
            10_000
        );
        assert_eq!(
            crop_jobs[1]["options"]["payload"]["pageCrops"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let (remove_jobs, _, _) =
            jobs(&PageOp::RemoveCrop { pages }, 10_001, None, &|| false).unwrap();
        assert_eq!(remove_jobs.len(), 2);
        assert_eq!(
            remove_jobs[0]["options"]["payload"]["pageCropRemovals"]
                .as_array()
                .unwrap()
                .len(),
            10_000
        );
        assert_eq!(
            remove_jobs[1]["options"]["payload"]["pageCropRemovals"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn delete_uses_the_editor_bookmark_policy_and_one_based_pages() {
        let (steps, _, _) = jobs(&PageOp::Delete { pages: vec![1] }, 3, None, &|| false).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0]["options"]["operation"],
            "deletePagesAndPruneBookmarks"
        );
        assert_eq!(steps[0]["options"]["pages"], json!([2]));
    }

    #[test]
    fn xref_repair_retries_once_reports_second_failure_and_honours_cancel() {
        let input = Path::new("original.pdf");
        let repaired = PathBuf::from("repaired.pdf");
        let op = PageOp::Delete { pages: vec![0] };

        // 1. Corrupt xref repairs once and retries on the repaired copy.
        let (mut repairs, mut seen) = (0usize, Vec::new());
        let (value, used) = run_with_xref_repair(
            input,
            &|| false,
            |path| {
                repairs += 1;
                assert_eq!(path, input);
                Ok(repaired.clone())
            },
            PathBuf::as_path,
            |path, from_repair| {
                seen.push((path.to_owned(), from_repair));
                if !from_repair {
                    Err(AttemptError::Operation(Error::new(
                        "corrupt-xref",
                        "broken xref",
                    )))
                } else {
                    Ok("done")
                }
            },
        )
        .unwrap();
        assert_eq!(value, "done");
        assert_eq!(used.as_deref(), Some(repaired.as_path()));
        assert_eq!(repairs, 1);
        assert_eq!(seen, [(input.to_owned(), false), (repaired.clone(), true)]);

        // 2. A second corrupt-xref failure is reported as today without a second repair.
        let (mut repairs, mut attempts) = (0usize, 0usize);
        let second = run_with_xref_repair(
            input,
            &|| false,
            |_| {
                repairs += 1;
                Ok(repaired.clone())
            },
            PathBuf::as_path,
            |_, _| -> Result<(), AttemptError> {
                attempts += 1;
                Err(AttemptError::Operation(Error::new(
                    "corrupt-xref",
                    format!("attempt {attempts}"),
                )))
            },
        )
        .unwrap_err()
        .into_error(&op);
        assert_eq!((repairs, attempts), (1, 2));
        assert_eq!(second.code, "delete");
        assert_eq!(second.message, "corrupt-xref: attempt 2");

        // 3. A non-corrupt-xref failure never runs repair.
        let mut repairs = 0usize;
        let other = run_with_xref_repair(
            input,
            &|| false,
            |_| {
                repairs += 1;
                Ok(repaired.clone())
            },
            PathBuf::as_path,
            |_, _| -> Result<(), AttemptError> {
                Err(AttemptError::Operation(Error::new(
                    "invalid-request",
                    "bad inserted pdf",
                )))
            },
        )
        .unwrap_err()
        .into_error(&op);
        assert_eq!(repairs, 0);
        assert_eq!(other.code, "delete");
        assert_eq!(other.message, "invalid-request: bad inserted pdf");

        // 4. A repair failure reports without retrying, and preserves `revision` unwrapped.
        let mut attempts = 0usize;
        let revised = run_with_xref_repair(
            input,
            &|| false,
            |_| -> Result<PathBuf, Error> { Err(Error::new("revision", "The source changed.")) },
            PathBuf::as_path,
            |_, _| -> Result<(), AttemptError> {
                attempts += 1;
                Err(AttemptError::Operation(Error::new(
                    "corrupt-xref",
                    "broken xref",
                )))
            },
        )
        .unwrap_err()
        .into_error(&op);
        assert_eq!(attempts, 1);
        assert_eq!(revised.code, "revision");

        // 5. Cancel before or during repair stops without retrying.
        let stopped = AtomicBool::new(false);
        let mut repairs = 0usize;
        let before_repair = run_with_xref_repair(
            input,
            &|| stopped.load(Ordering::Relaxed),
            |_| {
                repairs += 1;
                Ok(repaired.clone())
            },
            PathBuf::as_path,
            |_, _| -> Result<(), AttemptError> {
                stopped.store(true, Ordering::Relaxed);
                Err(AttemptError::Operation(Error::new(
                    "corrupt-xref",
                    "broken xref",
                )))
            },
        )
        .unwrap_err()
        .into_error(&op);
        assert_eq!(repairs, 0);
        assert_eq!(before_repair.code, "cancelled");

        stopped.store(false, Ordering::Relaxed);
        let mut attempts = 0usize;
        let after_repair = run_with_xref_repair(
            input,
            &|| stopped.load(Ordering::Relaxed),
            |_| {
                stopped.store(true, Ordering::Relaxed);
                Ok(repaired.clone())
            },
            PathBuf::as_path,
            |_, _| -> Result<(), AttemptError> {
                attempts += 1;
                Err(AttemptError::Operation(Error::new(
                    "corrupt-xref",
                    "broken xref",
                )))
            },
        )
        .unwrap_err()
        .into_error(&op);
        assert_eq!(attempts, 1);
        assert_eq!(after_repair.code, "cancelled");
    }
}
