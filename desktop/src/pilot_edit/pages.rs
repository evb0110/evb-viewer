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
    Error, PilotEdit, Removal, Slot,
    combine::{FileLoss, named_unless_told, pdf_losses},
    combine_progress::Progress,
    ensure_directory, kinds, modified_at, store_error, write,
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
    sync::Arc,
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
    /// Order edges clockwise, turn from PDF to display coordinates, then back for the target.
    pub(crate) fn facing(self, reference: u16, target: u16, opposite: bool) -> Self {
        let mut edges = [self.top, self.right, self.bottom, self.left];
        edges.rotate_right(usize::from(reference / 90) % 4);
        if opposite {
            edges.swap(1, 3);
        }
        edges.rotate_left(usize::from(target / 90) % 4);
        let [top, right, bottom, left] = edges;
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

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
    Blank {
        after: u32,
        whiteboard: bool,
    },
    Crop {
        pages: Vec<u32>,
        margins: Margins,
        /// Zero-based page on which the reader drew the margins.
        mirror_from: Option<u32>,
    },
    RemoveCrop {
        pages: Vec<u32>,
    },
    /// Normalizes page sizes via vector transform only (D49).
    EqualizeSizes {
        pages: Vec<u32>,
        instructions: Vec<EqualizePage>,
    },
    /// Each page becomes two, the half read first in front.
    Split {
        pages: Vec<u32>,
        direction: crate::output::Direction,
    },
}

impl PageOp {
    /// The diagnostic name and the `errors.pageOps` key of its failure.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rotate { .. } => "rotate",
            Self::Delete { .. } => "delete",
            Self::Move { .. } => "reorder",
            Self::Insert { .. } | Self::Blank { .. } => "insert",
            Self::Crop { .. } => "crop",
            Self::RemoveCrop { .. } => "removeCrop",
            Self::EqualizeSizes { .. } => "equalizeSizes",
            Self::Split { .. } => "split",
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
            | Self::EqualizeSizes { pages, .. }
            | Self::Split { pages, .. } => pages,
            Self::Insert { .. } | Self::Blank { .. } => &[],
        }
    }
}

/// A page operation frozen on the UI thread; `run` does the work on a worker.
pub struct PageTicket {
    pub(crate) review: crate::ocr::review::Drafts,
    op: PageOp,
    source: PathBuf,
    revision: String,
    document: Arc<Slot>,
    history: Arc<super::DocumentHistory>,
    /// The page count the view showed: a different document refuses the operation.
    count: u32,
    deletes: Vec<Removal>,
    written: Vec<Entity>,
    metadata: serde_json::Map<String, Value>,
    pages: Arc<[PageBox]>,
    /// What history names already; the store keeps it with both sides of the new entry.
    kept: BTreeSet<u64>,
    generation: u64,
    /// When the Assistant started this operation, the count of pages it had already removed.
    assistant_removals: Option<u32>,
}

/// A committed operation, waiting for the UI thread to record it.
pub struct Committed {
    label: String,
    after: u64,
    map: PageMap,
    parsed: Vec<Entity>,
    locked_reply_refs: BTreeSet<String>,
    inventory: super::AnnotationInventory,
    pages: Vec<PageBox>,
    metadata: crate::history::metadata::Metadata,
    equalized: Option<EqualizeOutcome>,
    losses: Vec<FileLoss>,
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
        losses: Vec<FileLoss>,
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
    pages.iter().map(|page| page.saturating_add(1)).collect()
}

fn failed(op: &PageOp, error: impl std::fmt::Display) -> Error {
    Error::new(op.name(), error)
}

fn preserve_page_error(op: &PageOp, error: Error) -> Error {
    let error = match op {
        PageOp::Insert { sources, .. } => super::combine::classify_input_error(error, sources),
        _ => error,
    };
    if matches!(
        error.code.as_str(),
        "cancelled"
            | "input"
            | "online-only"
            | "online-only-part"
            | "disk-full"
            | "temporary-disk-full"
            | "app-disk-full"
    ) || error.user_reason.is_some()
    {
        return error;
    }
    if super::is_full_disk(&error.message) {
        return Error::new("disk-full", error.message);
    }
    failed(op, error)
}

impl PilotEdit {
    /// Whether an edit may start now: the bytes' annotations are read and no page operation runs.
    pub fn editable(&self) -> bool {
        self.ready() && !self.paging
    }

    pub fn paging(&self) -> bool {
        self.paging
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
            review: Default::default(),
            count: pages.len() as u32,
            op,
            source: self.source.clone(),
            revision: revision.to_owned(),
            document: self.document.clone(),
            history: self.history.clone(),
            deletes: deleted.into_iter().map(Removal::of).collect(),
            written,
            metadata: self
                .history
                .metadata()
                .pending(pages.len() as u32, &self.untitled),
            pages,
            kept: self.history.file_revisions(),
            generation: self.generation,
            assistant_removals: None,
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
            label,
            after,
            map,
            parsed,
            locked_reply_refs,
            inventory,
            pages,
            metadata,
            equalized,
            losses,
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
        history.label_page_change(label);
        history.set_locked_reply_refs(locked_reply_refs);
        history.inventory = Some(inventory);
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
                losses,
                change: super::Committed {
                    before,
                    after: self.content(),
                },
            },
        })
    }

    #[cfg(test)]
    pub fn page_map_for_test(&mut self, map: PageMap) {
        Arc::make_mut(&mut self.history).page_map_for_test(map);
    }

    #[cfg(test)]
    pub fn record_rotation_for_test(
        &mut self,
        pages: &[PageBox],
        metadata: crate::history::metadata::Metadata,
    ) {
        let history = Arc::make_mut(&mut self.history);
        history
            .record_pages(
                2,
                PageMap::touch(pages.len() as u32, &[0]).unwrap(),
                vec![],
                metadata,
                None,
                pages,
            )
            .unwrap();
        history.label_page_change("rotate page 1".into());
        self.generation += 1;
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

/// A read-only operation freezes the same edit plan as Extract. Applying it creates a private
/// PDF and never advances the save frontier or adopts a working revision.
#[cfg_attr(test, derive(Clone))]
pub struct OutputEdits {
    document: Arc<Slot>,
    history: Arc<super::DocumentHistory>,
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
            history: self.history.clone(),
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
    pub(crate) fn needs_write(&self) -> bool {
        !self.deletes.is_empty() || !self.written.is_empty() || !self.metadata.is_empty()
    }

    pub fn apply(&self, input: &Path, stop: &Stop) -> Result<(Option<Scratch>, PathBuf), Error> {
        with_edits(
            (&self.document, &self.history),
            input,
            &self.deletes,
            &self.written,
            &self.metadata,
            &self.pages,
            stop,
        )
    }
}

/// The current bytes with every unsaved edit in them, read where `input` is: `input` itself when there
/// is none. The private copy lives in the returned scratch.
fn with_edits(
    slot: (&Slot, &super::DocumentHistory),
    input: &Path,
    deletes: &[Removal],
    written: &[Entity],
    metadata: &serde_json::Map<String, Value>,
    pages: &[PageBox],
    stop: &Stop,
) -> Result<(Option<Scratch>, PathBuf), Error> {
    if deletes.is_empty() && written.is_empty() && metadata.is_empty() {
        return Ok((None, input.to_owned()));
    }
    let (slot, stop) = (Some(slot), Some(stop));
    let (scratch, output, _) = write(input, deletes, written, metadata, pages, slot, stop)?;
    Ok((Some(scratch), output))
}

/// The page boxes of the PDF at `path`, reopened by the engine.
fn page_boxes(path: &Path, stop: &Stop) -> Result<Vec<PageBox>, Error> {
    let sizes = engine::read_page_sizes_cancellable(path, &|| stop.stopped())?;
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
fn page_count(path: &Path, stop: &Stop) -> Result<u32, Error> {
    Ok(engine::read_page_sizes_cancellable(path, &|| stop.stopped())?.page_count)
}

/// The engine jobs of `op` on a `count`-page document, its inputs after the edited one, and its map.
/// `insert`: the PDFs to insert and their total page count.
fn jobs(
    op: &PageOp,
    sheets: &[PageBox],
    insert: Option<(Vec<PathBuf>, u32)>,
) -> Result<(Vec<Value>, Vec<PathBuf>, PageMap), Error> {
    let count = sheets.len() as u32;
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
        PageOp::Crop {
            pages,
            margins,
            mirror_from,
        } => {
            if !margins.valid() || mirror_from.is_some_and(|reference| reference >= count) {
                return Err(failed(op, "Invalid crop margins"));
            }
            let map = PageMap::touch(count, pages).map_err(map_error)?;
            let batched: Vec<Value> = pages
                .chunks(batch_size)
                .map(|chunk| {
                    let crops: Vec<Value> = chunk
                        .iter()
                        .map(|page| {
                            let margins = mirror_from.map_or(*margins, |reference| {
                                margins.facing(
                                    sheets[reference as usize].rotation,
                                    sheets[*page as usize].rotation,
                                    reference % 2 != page % 2,
                                )
                            });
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
        PageOp::Insert { after, .. } | PageOp::Blank { after, .. } => {
            let (source, inserted) = insert.expect("an insertion has its source PDF");
            let map = PageMap::insert(count, *after, inserted).map_err(map_error)?;
            let job = json!({"kind": "pdf-operation",
                "options": {"operation": "insertPages", "afterPage": after}});
            (vec![job], source, map)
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
        PageOp::Split { pages, direction } => {
            let map = PageMap::split(count, pages).map_err(map_error)?;
            let job = json!({"kind": "pdf-operation", "options": {
                "operation": "splitPagesInTwo",
                "payload": {"pages": pages, "direction": direction.name()},
            }});
            (vec![job], Vec::new(), map)
        }
    })
}

/// Where a running operation is.
#[derive(Clone, Copy, Debug)]
pub enum PageProgress {
    /// The engine did so many of so many steps.
    Steps(u32, u32),
    /// Insert reads its files, writes their pages, or can no longer stop.
    Files(Progress),
}

impl PageTicket {
    /// Marks this operation as started by the Assistant, carrying the count of pages it had
    /// already removed so any deletion is committed with the new revision in one manifest write.
    pub fn by_agent(mut self, prior_removed_by_assistant: u32) -> Self {
        self.assistant_removals = Some(prior_removed_by_assistant);
        self
    }

    /// Runs the operation and commits its result as the working revision. Runs on a worker, holding
    /// the document's directory.
    #[cfg(test)]
    pub fn run(self) -> PagesDone {
        self.run_cancellable(&Stop::default(), |_| {})
    }

    /// The same, telling where it is. A `stop` before the commit ends it with the code `cancelled`
    /// and leaves the document as it was.
    pub fn run_cancellable(self, stop: &Stop, on_progress: impl FnMut(PageProgress)) -> PagesDone {
        let generation = self.generation;
        match self.commit(stop, on_progress) {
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
        stop: &Stop,
        on_progress: impl FnMut(PageProgress),
    ) -> Result<(Option<Committed>, Option<EqualizeOutcome>), Error> {
        let Self {
            op,
            source,
            revision,
            document,
            history,
            count,
            deletes,
            written,
            metadata,
            pages,
            mut kept,
            mut review,
            generation,
            assistant_removals,
        } = self;
        let stopped = || stop.stopped();
        let going = || match stopped() {
            true => Err(Error::new("cancelled", "Cancelled")),
            false => Ok(()),
        };
        going()?;
        let mut slot = document.hold();
        crate::store::drill::delay_at("page-operation");
        let directory = ensure_directory(&mut slot, &document, &source, &revision)?;
        let expected = directory.state().current.map(|current| current.id);
        let input = document.base(directory, None)?;
        let edit = |path: &Path| {
            with_edits(
                (&document, &history),
                path,
                &deletes,
                &written,
                &metadata,
                &pages,
                stop,
            )
        };
        // An append can succeed and leave the bad index for the first page operation.
        // Repair the original once and replay pending edits, never repair an intermediate.
        let mut attempted = false;
        let mut repair = |error: Error| {
            if attempted || error.code != "corrupt-xref" {
                return Err(error);
            }
            attempted = true;
            going()?;
            // Save or a moved original can give the selected base a different revision from the tab.
            let revision = engine::file_revision(&input.path)?;
            let (scratch, repaired) = super::optimize::repaired(&input.path, &revision, &stopped)?;
            let (edited, base) = edit(&repaired)?;
            Ok((edited.or(Some(scratch)), base))
        };
        let (_edited, base) = edit(&input.path).or_else(&mut repair)?;
        if page_count(&base, stop)? != count {
            return Err(Error::new(
                "revision",
                "The document changed. Nothing was changed.",
            ));
        }
        // Keep PDFs separate through the final insert. A temporary combined
        // form loses the source identity of a button disabled by the last rename.
        going()?;
        let mut on_progress = on_progress;
        let mut losses = Vec::new();
        let mut insertion_scratch = Vec::new();
        let mut originals = vec![&source];
        let inserted = if let PageOp::Blank { after, whiteboard } = &op {
            let bytes = if *whiteboard {
                crate::whiteboard::build_blank_pdf(1)
            } else {
                let page = after
                    .checked_sub(1)
                    .and_then(|i| pages.get(i as usize))
                    .ok_or_else(|| failed(&op, "Missing page before insertion"))?;
                crate::whiteboard::blank_sheets(1, page.turned_size(0))
            };
            let scratch = Scratch::create().map_err(super::scratch_error)?;
            let path = scratch.path().join("blank.pdf");
            std::fs::write(&path, bytes).map_err(super::scratch_error)?;
            insertion_scratch.push(scratch);
            Some((vec![path], 1))
        } else if let PageOp::Insert { sources, .. } = &op {
            let mut told = |at| on_progress(PageProgress::Files(at));
            told(Progress::new(sources.len()));
            let mut paths = Vec::new();
            let mut total = 0u32;
            let mut offset = 0;
            let pdf = |path: &Path| crate::application::format(path) == Some("pdf");
            for group in sources.chunk_by(|a, b| !pdf(a) && !pdf(b)) {
                going()?;
                let (holder, path, lost) =
                    super::combine::one_pdf_reporting(group, stop, &mut |at| {
                        if let Some(at) = at.in_batch(offset, sources.len()) {
                            told(at);
                        }
                    })
                    .map_err(|error| match error {
                        // A group of one does not know that other files come with it.
                        Some(error) if group.len() == 1 => {
                            preserve_page_error(&op, named_unless_told(error, sources, offset))
                        }
                        Some(error) => preserve_page_error(&op, error),
                        None => Error::new("cancelled", "Cancelled"),
                    })?;
                insertion_scratch.extend(holder);
                losses.extend(lost);
                originals.push(&group[0]);
                // A single PDF passes through conversion unopened. Here we
                // know exactly which file the engine was trying to read.
                let pages = page_count(&path, stop)
                    .map_err(|error| named_unless_told(error, sources, offset))?;
                total = total
                    .checked_add(pages)
                    .ok_or_else(|| failed(&op, "Too many pages to insert"))?;
                paths.push(path);
                offset += group.len();
            }
            told(Progress::writing(sources.len()));
            Some((paths, total))
        } else {
            None
        };
        let (batched_jobs, extra, map) = jobs(&op, &pages, inserted)?;
        let batch_count = batched_jobs.len() as u64;
        let mut current = base.clone();
        let mut step_scratch = None;
        let mut last_report = Value::Null;
        for (index, step) in batched_jobs.into_iter().enumerate() {
            let mut run = |path: &Path| {
                let inputs: Vec<&Path> = std::iter::once(path)
                    .chain(extra.iter().map(PathBuf::as_path))
                    .collect();
                let scratch = Scratch::create().map_err(super::scratch_error)?;
                let result = engine::run_cancellable(
                    &inputs,
                    &scratch,
                    step.clone(),
                    &stopped,
                    |done, total| {
                        if batch_count == 1 || total == 0 {
                            on_progress(PageProgress::Steps(done, total));
                        } else {
                            let fraction = 10_000 * u64::from(done.min(total)) / u64::from(total);
                            let overall = (10_000 * index as u64 + fraction) / batch_count;
                            on_progress(PageProgress::Steps(overall as u32, 10_000));
                        }
                    },
                )?;
                Ok((scratch, result))
            };
            let (scratch, result) = run(&current)
                .or_else(|error| {
                    if index != 0 {
                        return Err(error);
                    }
                    let (_scratch, repaired) = repair(error)?;
                    run(&repaired)
                })
                .map_err(|error| preserve_page_error(&op, error))?;
            if result.output.is_some() || matches!(op, PageOp::EqualizeSizes { .. }) {
                last_report = result.report;
            }
            if let Some(next_output) = result.output {
                current = next_output;
                step_scratch = Some(scratch);
            }
        }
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
        for (input, lost) in pdf_losses(&last_report["data"]) {
            let file = originals
                .get(input)
                .and_then(|path| super::combine::file_name(path));
            if let Some(file) = file {
                let loss = FileLoss { file, lost };
                if !losses.contains(&loss) {
                    losses.push(loss);
                }
            }
        }
        let output = current;
        // The result must reopen with the pages the operation predicts.
        let predicted = map.next_count();
        // One read after the other: each is its own engine process with the whole worker budget.
        let next_pages = page_boxes(&output, stop)?;
        if last_report["pageCount"].as_u64() != Some(u64::from(predicted))
            || next_pages.len() as u32 != predicted
        {
            return Err(failed(&op, "The edited PDF did not reopen as expected"));
        }
        let (parsed, locked_reply_refs, inventory) =
            kinds::read_with_inventory(&output, predicted as usize, stop)?;
        let read_metadata = super::metadata::read_cancellable(&output, predicted, stop)?;
        input.check()?;
        drop(input);
        // PDF edits went into the output. Carry the separate review draft to its
        // new ordinals in the same commit, before the UI can schedule another write.
        review.moved(Some(&map), None);
        let drafts = super::recovery::record_with_review(
            None,
            &review,
            generation + 1,
            directory.id(),
            directory.snapshot().next,
        )
        .map_or(DraftsAfter::Clear, DraftsAfter::Replace);
        let mutation = Mutation {
            change: Change::Rewrite {
                source: Source::Path(&output),
                imported: false,
                open_only: false,
                destination: None,
            },
            drafts,
            // Page numbers and geometry change: search and selection read the text afresh.
            inherit_text_identity: false,
        };
        if let PageOp::Insert { sources, .. } = &op {
            on_progress(PageProgress::Files(Progress::finishing(sources.len())));
        }
        let removed_by_assistant = assistant_removals.and_then(|prior| {
            let removed = map.removed_count();
            (removed > 0).then(|| prior.saturating_add(removed))
        });
        // A cancel that arrived after the engine finished still leaves the document as it was.
        going()?;
        match directory
            .mutate_with_assistant_removals(expected, mutation, removed_by_assistant)
            .map_err(store_error)?
        {
            MutationResult::Committed(committed) => {
                kept.extend([expected.unwrap_or(1), committed.id]);
                document.keep_revisions(directory, kept);
                let target = match op.pages() {
                    [] => "pages".into(),
                    [p] => format!("page {}", p + 1),
                    pages if pages.len() <= 6 => format!("pages {:?}", one_based(pages)),
                    pages => format!("{} pages (first {})", pages.len(), pages[0] + 1),
                };
                Ok((
                    Some(Committed {
                        label: format!("{} {target}", op.name()),
                        after: committed.id,
                        map,
                        parsed,
                        locked_reply_refs,
                        inventory,
                        pages: next_pages,
                        metadata: read_metadata,
                        equalized,
                        losses,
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
    let runs = crate::page_range::runs(one_based(pages));
    let ranges = crate::page_range::format_runs(runs.iter().copied(), "-", ",", |n| n.to_string());
    let candidate = format!("{stem} ({ranges}).pdf");
    let max_bytes = crate::store::publication::MAX_PATH_COMPONENT_BYTES;
    if candidate.len() <= max_bytes {
        return candidate;
    }
    let page_count: u64 = runs
        .iter()
        .map(|&(start, end)| u64::from(end) - u64::from(start) + 1)
        .sum();
    // Keep the `.pdf` extension and stay within the 255-byte filesystem component limit.
    let summary = if page_count > 1 {
        let first = runs[0].0;
        let last = runs[runs.len() - 1].1;
        format!("{first}-{last} ({page_count} pages)")
    } else {
        ranges
    };
    let suffix = format!(" ({summary}).pdf");
    if suffix.len() >= max_bytes {
        let fallback = format!("extract ({page_count} pages).pdf");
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
    fn mirrored_crop_swaps_visual_left_and_right_across_0_90_180_270_and_mixed_rotations() {
        let margins = Margins {
            top: 10.,
            bottom: 60.,
            left: 15.,
            right: 25.,
        };
        // Expected engine edges in physical top, bottom, left, right order.
        let unchanged = [10., 60., 15., 25.];
        let swap_x = [10., 60., 25., 15.];
        let swap_y = [60., 10., 15., 25.];
        for (rotations, reference_page, expected) in [
            ([0; 4], 0, [unchanged, swap_x, unchanged, swap_x]),
            ([90; 4], 0, [unchanged, swap_y, unchanged, swap_y]),
            ([270; 4], 1, [swap_y, unchanged, swap_y, unchanged]),
            ([0, 180, 0, 180], 0, [unchanged, swap_y, unchanged, swap_y]),
            (
                [0, 90, 180, 270],
                0,
                [
                    unchanged,
                    [15., 25., 10., 60.],
                    [60., 10., 25., 15.],
                    [25., 15., 60., 10.],
                ],
            ),
        ] {
            let boxes = rotations.map(|rotation| PageBox {
                view_box: [0., 0., 300., 200.],
                rotation,
                user_unit: 1.,
            });
            let (steps, _, _) = jobs(
                &PageOp::Crop {
                    pages: vec![0, 1, 2, 3],
                    margins,
                    mirror_from: Some(reference_page),
                },
                &boxes,
                None,
            )
            .unwrap();
            assert_eq!(steps.len(), 1);
            let crops = steps[0]["options"]["payload"]["pageCrops"]
                .as_array()
                .unwrap();
            assert_eq!(crops.len(), 4);
            for (page, [top, bottom, left, right]) in expected.into_iter().enumerate() {
                assert_eq!(
                    crops[page],
                    json!({"pageIndex": page, "top": top, "bottom": bottom, "left": left,
                        "right": right, "physical": true}),
                    "rotations {rotations:?}, reference {reference_page}, page {page}"
                );
            }
        }
    }

    #[test]
    fn rotate_crop_and_remove_crop_split_into_10k_page_batches() {
        let pages: Vec<u32> = (0..10_001).collect();
        let sheets = vec![
            PageBox {
                view_box: [0., 0., 100., 100.],
                rotation: 0,
                user_unit: 1.
            };
            pages.len()
        ];
        let (rotate_jobs, _, _) = jobs(
            &PageOp::Rotate {
                pages: pages.clone(),
                angle: 90,
            },
            &sheets,
            None,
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
                mirror_from: None,
            },
            &sheets,
            None,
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

        let (remove_jobs, _, _) = jobs(&PageOp::RemoveCrop { pages }, &sheets, None).unwrap();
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
        let (steps, _, _) = jobs(
            &PageOp::Delete { pages: vec![1] },
            &[PageBox {
                view_box: [0., 0., 100., 100.],
                rotation: 0,
                user_unit: 1.,
            }; 3],
            None,
        )
        .unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0]["options"]["operation"],
            "deletePagesAndPruneBookmarks"
        );
        assert_eq!(steps[0]["options"]["pages"], json!([2]));
    }

    #[test]
    fn preserve_page_error_keeps_online_only_and_disk_full_codes_for_insert() {
        let op = PageOp::Insert {
            after: 0,
            sources: vec![PathBuf::from("remote.pdf")],
        };
        assert_eq!(
            preserve_page_error(&op, Error::new("online-only", "remote.pdf")).code,
            "online-only"
        );
        let number = if cfg!(windows) { 112 } else { 28 };
        for code in ["online-only", "online-only-part"] {
            let classified = Error::new(code, format!("Scan (os error {number}).png"));
            assert_eq!(preserve_page_error(&op, classified.clone()), classified);
        }
        let part = Error::new("online-only-part", "component read timed out");
        assert_eq!(preserve_page_error(&op, part.clone()), part);
        // The final insert can also fail after the initial page count succeeded.
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("cold.pdf");
        let _online = crate::application::online::FakeOnline::mark(&source);
        let direct = PageOp::Insert {
            after: 0,
            sources: vec![source],
        };
        #[cfg(unix)]
        let timeout = std::io::Error::from_raw_os_error(libc::ETIMEDOUT);
        #[cfg(windows)]
        let timeout = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        assert_eq!(
            preserve_page_error(&direct, timeout.into()).code,
            "online-only"
        );
        let temp_full =
            super::super::scratch_error(std::io::Error::from(std::io::ErrorKind::StorageFull));
        let kept_temp = preserve_page_error(&op, temp_full);
        assert_eq!(kept_temp.code, "temporary-disk-full");
        assert!(matches!(
            kept_temp.user_reason,
            Some(crate::engine::UserReason::TemporaryDiskFull(_))
        ));
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        assert_eq!(
            preserve_page_error(&op, Error::new("io", format!("write failed: {enospc}"))).code,
            "disk-full"
        );
        assert_eq!(
            preserve_page_error(&op, Error::new("corrupt-xref", "bad pdf")).code,
            "insert"
        );
    }
}
