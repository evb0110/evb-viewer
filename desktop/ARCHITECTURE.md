# EVB Viewer Next ownership map

Paths start at `desktop/src`. Follow the lifetime of the thing you are changing.
Two panes can show one working document at different zooms. A pane can lose all its pixels and still own its position.
A save can change the bytes both panes read while the user continues editing.

## Execution and dependency direction

- On the GPUI thread, `application` admits activations, `workspace` routes them to windows, and each window hosts `viewport::Viewer` entities. Input, focus, entity updates, layout and paint callbacks run here.
- Window and reader code call each other for hosting, commands and notifications. Put topology decisions in the window and document decisions in the shared document. Pass values down to layout, history, storage and engine code. None should need the focused window to interpret a request.
- Feature code composes `ui` controls and uses `shell` for actions, preferences, strings and theme. Controls emit choices. Their caller decides what a choice does.
- Off the UI thread, workers probe files, drive readers, index text, persist drafts and checkpoints, run jobs and talk to providers. Send results back to the owning entity and check the identity they were started for.
- `engine` owns the document engine pipe protocol and validates replies. The sibling `evb-engine view` child serves repeated reads. `evb-engine run` handles individual operations. Prepared pages and raster work belong in the engine process. GPUI owns rendering to the window.
- Assistant servers dispatch through a UI bridge. Provider children, OS print services and update installers have their own lifetimes. They get no implicit permission to edit documents.

## Opening, moving and closing

| Lifetime | Owner and entry point |
|---|---|
| Process activation | `application::Instance` arbitrates the instance. `application::Workspace` orders the open queue. `application::grant::Grant` carries admitted file access into the open. |
| The file about to be opened | `application::ahead::Ahead` holds one file while the mouse rests on its Recent row or its button is down. It opens through `open_granted` like every queued file, so `Readers::find` hands the click its reader. Dropping the file stops its engine. |
| Across windows | `workspace::session::Session` registers documents weakly, holds the reader registry, routes to the front window and owns recent history, closed tabs, restore and quit coordination. |
| Window | `workspace::window::WorkspaceWindow` hosts viewers, handles focus, transfer and close. Change panes and tab order through `workspace::model::Model` and its `layout::Node` split tree. |
| Tab | `viewport::tab::Tab` on the Viewer binds the shared owner, observation and generation. Use `linked_seed` for a split, `ViewState` for position and `workspace::navigation::History` for Back and Forward. |
| Open commit | `Viewer::commit_open` alone turns `Presenting` into `Open`: it dismisses Start and records Recent Files. Until then `keeping_start_while_opening` holds the window's names, menus and toolbar on Start; chrome asks `shown_title`, not `title`. A view off screen commits once its document is read. |
| Cold tab | `Viewer::release_cold` saves a `ColdTab` and releases the reader. `resume_if_cold` opens again. A changed file gets a new document on attach. |
| Warm tab never shown | Once the tab in front shows its page, `WorkspaceWindow::reconcile_tab_lifecycle` calls `Viewer::draw_behind`, which plans the first view as read-ahead. |
| Working document | `workspace::document::SharedDocument` owns the grant, working read lease, generation, edits, drafts and page moves. Use `view_path` for readable bytes and `moves_since` for page correspondence. |
| One open view | `viewport::Document` holds a revision projection, page sizes, text, tiles, search and edit snapshots. `Viewer::shared_changed` observes the owner and `reopen` replaces the projection. |
| Close | `Viewer::may_close` reports a `workspace::close::Decision`. The session and window coordinate `Confirmations` across surviving views. `application::shutdown::Owner` ends the process via `jobs::shutdown::Coordinator`. |

**Gap.** Split, cold attach and reopen each decide which state can cross a revision. Keep that decision in `viewport::tab` using the shared generation and page map.

## From input to a visible page

1. `shell::commands::Action` supplies the descriptor, shortcut and state for a `Focus`. Route actions to the window or the reader's `viewport::controls` handler. `field::Field` owns local text editing, composition and field undo.
2. `viewport::input` routes page presses, moves and releases. `Viewer::drag` covers page gestures, `editor::Editor` carries annotation gestures, `thumbnails::Rail` owns page-list interaction and `scan::Workspace` owns scan interaction (both under `viewport`); `viewport::scan::handles` gives each thing the pointer can drag there a keyboard handle that uses the same commit.
3. `viewport::wheel::Stream` interprets wheel input. `Viewer` owns `Zoom`, page, rotation, scroll, anchor and settling. Use `zoom_to` and the existing scroll paths. `layout::LayoutCache`, `Geometry` and `Anchor` map page space to the view. Zooming around a point (`Geometry::zoomed`) keeps that point in place even outside the normal scroll range. The slack this takes is part of `Scroll`: it scales with the zoom, `Geometry::scrolled` uses it up, and any placement through `scroll_for_anchor` drops it. Ask `AxisRange` for the range instead of clamping. The scan preview uses the same arithmetic. Every new size (window, split, divider, sidebar), linked view and reopened view lands on `Viewer::live_anchor`, the place at the top edge, through `Viewer::land`. `window::split_lengths` shares out page areas, so a lower pane's tab strip costs both sides the same.
   In single-page mode a gesture's first turn is immediate and each further one costs the row's height in travel (`Stream`; slow momentum counts for nothing).
   `viewport/scrollbar.rs` owns the one scrollbar there too: (row + how far inside it, slack aside) / rows; `Quiet` is fed the same position.
4. `ui::content_size` removes window decorations. `WorkspaceWindow` assigns each pane before render. `Viewer::fit_before_toolbar` computes the displayed page and zoom. Canvas prepaint calls `prepare` with measured bounds.
5. `Viewer::prepare` plans visible tiles, rail and speculative work. `Viewer::engine_asks` says what may be asked for while something moves or after it. `send_requests` orders visible detail, text and background work under in-flight limits. Idle PDF previews also use `dispatch_next_idle_preview` and `preview_cache::DocCache`. Both read `engine_asks`.
   A document appears once its first view can be painted (`Tiles::viewport_ready`). The page list waits for that. `Reader::prepare_page` has the engine read the first page while the view is still being laid out.
6. `viewport::reader::Readers` shares a `Reader` for an open revision. Each view has a `Client`. Submit and withdraw interest through it. The queue coalesces work. One worker drives `session::Session` and its `engine::ViewProcess`, including cancellation and restart.
7. `tiles::Tiles` owns keyed requests, delivery, retained substitutes and draining. `Viewer::pump` returns replies to the UI thread. Check document, plan and appearance in the reply and delivery paths before display. `Viewer::frame` builds the picture. `PageTurnHold` can keep a whole frame. `stretched::StretchedPictures` fades a substitute once sharp content arrives. `quiet::Quiet` covers the pages with one strip while they pass too fast to draw.
8. `Viewer::painted` combines page and rail use, advances drains and returns images for window removal. `Viewer::holds_picture` answers whether one is still shown. `viewport::health::Health` tracks failures and hidden release. Clear held frames when retiring their reader.
9. `ledger::Pool` sets process policy. Each Viewer has a `ledger::Ledger` account. Tiles reserve CPU bytes before dispatch, charge GPU on paint and return leases after retirement. Hidden views yield their share. This accounts for tile reservations, not total process memory or every preview. Scan Cleanup previews are limited separately, in bytes, by the same policy's `cpu_bytes`; a hidden tab keeps only the shown one.

**Gaps**
- Gesture termination spans input and tool code. Let `viewport::input` route termination once and the active tool settle its payload.
- Predicted and measured page bounds can differ. Keep pane subdivision in `WorkspaceWindow` and one page-area calculation in `Viewer`.
- Canceled image drafts can leave decoded images in `viewport::figures::Rasters`. That cache should bound and retire its own entries.

## Text, changes and persistence

- `selection::layer::Layer` owns per-view text reads, placement, links and selection. Use its hit and copy paths. `selection::Inventory` supplies text semantics, for a DjVu page from its text zones. `search::Pool` belongs to the shared document. Each view's `search::Search` owns its query stream.
- `viewport::editor::Editor` owns the active tool and transient intent. Commit through `SharedDocument` and its `pilot_edit::PilotEdit`. The view's copy paints previews. `viewport::annotations::Settling` keeps appearances across a save until replacement pixels arrive.
- `Viewer::finish_note` finishes an open note, label or picture before a command. It applies a picture through `Viewer::finish_image`, which tab changes, moves and closing call too. Only Escape and Cancel throw a picture away. `Editor::busy` means a running job, never an open editor.
- `history::document::DocumentHistory` orders commands through `history::ledger::Ledger` over annotations, metadata and file checkpoints. A file checkpoint keeps everything on its other side: store revision, annotations and metadata. A Save changes only the live side, so a step can swap the two in one store commit. `PilotEdit::begin_step` answers a step of annotations at once and gives a `StepTicket` for a file step; `SharedDocument::run_step` runs that ticket on a worker and replays the step on the live history, so never swap bytes on the UI thread. The commit checks contents, not metadata, and refuses a side whose bytes are gone. Pending edits are measured against the working bytes, never against the published file. `DocumentHistory` also bounds the disk and the memory its file checkpoints keep. Use `history::pages::PageMap` for structural changes. Apply undo once to the shared history.
- `PilotEdit::dirty` includes unpublished work. `SharedDocument::unsaved` includes note drafts too. Close accounts for the particular note and surviving views. Never infer changed state from the tab title.
- `SharedDocument::begin_save` captures a `pilot_edit::SaveTicket`. Settle `SaveDone` through `finish_save` against the captured frontier. Later changes stay dirty. Preserve Save versus Save As on failure.
- `store::Store` opens the profile. `store::directory::DocumentDirectory` owns the revision transaction and recovery. Use `store::lease`, `witness`, `signed`, `publication` and `replace` for file authority and publication. Distinguish a committed change with a warning from a failed write. `publication` alone decides whether a file a Save replaced may be deleted: only when its bytes are the ones the document knows.
- `SharedDocument` coalesces draft writes and exposes `flush_drafts`. `workspace::session::Session` owns the checkpoint writer and startup restore through `workspace::checkpoint::Checkpoints` and `Claim`. A workspace checkpoint records where to resume. The directory holds recoverable document work. `pilot_edit::recovery` reads each entry of a stored draft on its own; `pilot_edit::late_edits` replays what no open editor can show after the read of the bytes, and puts a change of an earlier read only onto an annotation the draft's `heldFields` prove. `store::installed::left_out` keeps a durable copy of a draft read only in part, before anything replaces it, and names it until the reader closes the notice and again at the first Save.
- `store::installed::next` takes the work of EVB Viewer Next into this profile, after `installed::Chosen` has found and locked the store and before settings are read or the store opens. Nothing else reads or writes Next's profile. Renaming that profile aside commits the move. Add a new kind of user file in the profile to it, and to `stable_import::merge_profile` when it is a choice rather than work.
- `updates::Updates` in EVB Viewer Next also owns the move to EVB Viewer: once Next is up to date it offers EVB Viewer's own release as one more update. `updates::successor` hands over and `evb_updater::successor` installs, starts and later removes the apps. Neither touches a profile except for `handover.json`. On Linux the package manager replaces and removes Next, so neither runs there.

## Adding a document operation

- For page changes, start with `SharedDocument::pages_blocked` and `run_pages_cancellable` in `workspace/document_pages.rs`. Return a page map when correspondence is known. For a new output format, follow `output::Export` with its guarded `output::publication::Destination`; one new PDF goes through `output::pdf_copy::PdfCopy` (Extract, Optimize). The annotations list as text or Word goes through `output::annotations::save`. Keep the destination separate from the working revision.
- For a new command, add the `Action`, its focus rules and menu binding, then invoke the same operation from shortcuts, toolbar and accessibility activation. A new assistant entry must also pass its scope and live guard.
- For new dimensions, keep physical values in points and derive display units. Use the placed page's combined rotation for screen measurements. Keep the document's intrinsic rotation for file operations.

## Operations and presentation

| Need | Where to add it |
|---|---|
| Durable processing | `jobs::Supervisor` admits attempts, owns scratch, checkpoints, progress and stop through child exit. Submit a `jobs::Spec`, consume `Update` and route cancellation to the owner. A worker drives each attempt. The document or output path decides what to commit. Short engine calls can use `engine::run` or `run_cancellable` without durable job state. |
| Feature progress | `ocr::session::Session` on the document owns OCR. `viewport::export::Export` owns reader export activity. `scan::review::Review` on the document owns scan work and `viewport::scan::Workspace` owns its UI. Use `task_manager::Sampler` for observation. |
| Work over many pages | `evb_native_support::batch::run_ordered_batch` in the engine runs pages in parallel and finishes them in order. Its budget counts decoded bytes against `Host::memory_mb`. A page beyond the normal limits is drawn through `ImageBudget::for_job`, one at a time in the process. Do not add another page loop or a fixed size cap. |
| Dialog | `viewport::controls::Controls` owns reader panels and focus return. Render `ui::Dialog` from caller state. Window-level prompts stay with their window. |
| Picture placed on a page | `pilot_edit::prepare_image` turns every accepted format into the PNG or JPEG a draft and Save carry, off the UI thread. An SVG goes through `svg`, which draws it in a child process that ends with the app, has a limit on time and memory, opens nothing the picture names, and refuses one with HTML in it, which would be missing from the drawing. |
| Menu or picker | Use `shell::menus` for action presentation, `ui::menu::Menu` for menu navigation and dismissal, `ui::Popover` or `ui::Select` for anchored choices. Handle the emitted choice once. |
| Asking for existing files | `shell::picker::Files` lists only the types its command takes and names the dialog. Do not call `prompt_for_paths` elsewhere. |
| User-visible failure | The operation owns the result. Use `shell::catalog::Strings` for wording, field or panel feedback for correctable input, `viewport::health` for page failures and `WorkspaceWindow::add_notices` for failures that must survive a tab. Its `ui::ToastHost` owns queueing, pause and expiry. |
| Message for a screen reader | `shell::status::Message` puts the role, name, value and live setting on the element that only draws the text. `Voice::Quiet` is for progress and for text another message already speaks. Do not set `Role::Status` or `Role::Alert` elsewhere. |
| Preference or control | Apply a `shell::settings::PreferenceEdit` through global `Settings`. Read `Preferences`, `shell::theme::Theme` and `ui::tokens`. `ui::contrast::palette` chooses between light, dark and the system's contrast theme. Start with [the control guide](src/ui/README.md), `ui::IconButton`, `NumberField`, `Slider` or `ProgressBar`. |
| Resizable panel edge | `ui::Sash` (`desktop/src/ui/sash.rs`) owns the 1 px rest hairline (`Sash::GAP`), 3 px active/hover/focus line, catching area, resize cursor, single drag state, Escape restore, double-click reset, and keyboard stepping. Callers supply geometry, limits, default size, and one size callback. |
| Draggable page or frame handle | `ui::handle` (`desktop/src/ui/handle.rs`) owns the handle look (10 px white box with 1 px accent border, 2 px radius, accent hover fill), 18 px catching size, and direction-to-resize-cursor mapping. Geometry and drag effects stay with their owners. |
| Background content | `ui::Kept<K, T>` owns every surface's background-read content, key, task and 300 ms `DelayedLoading`. Paint reads `shown()`, commands act on `current()`, and `waiting_shown()` gates the single loading mark. Controls stay in place across reads and empty states, dimmed when unavailable (keeping their look for 300 ms while waiting). Call `forget()` only when switching, closing, or protecting a document, never for a new page, revision, or setting. |
| Animation | `ui::motion` owns menu and overlay entrances, expansion, the loading circle (`icon`), bars that glide (`glide`) or run without an end (`sweep`) and turning carets. Use GPUI animation time and reduced-motion handling. `ToastHost` owns countdown time. Reader deadlines and `ui::motion::DelayedLoading` belong to `ui::Kept` and the view. |
| Default app for PDF and DjVu | `default_app` reads the system's choice off the UI thread, decides when to offer and changes it only on the user's click. Settings and the toast read its status. |
| Drawing without the graphics driver | GPUI's renderer owns the switch within a process (`vendor/gpui_renderer_d3d11/src/software.rs`). `application::graphics` owns the mark a driver leaves when it ends the process, the notice, and the message for a start that nothing can draw. |
| Crash report | `crash_report` keeps a report in the profile, asks once and sends only with the consent in `Settings`. The panic hook and `engine` hand it a crash. It takes names and numbers of this program, never a message, a path or document text, and deletes only files it made. |
| Staying awake for a long job | `jobs::Supervisor::prevents_idle_sleep` names the kinds of work that count. `application::stay_awake_for_jobs` holds the one request to the system. Add a kind there, not a second request. |
| Files for the Combine list from outside | `--combine` or several pictures on the command line reach `application::submit_to_combine`, also from a second process. The front window adds them to its open Combine page. That page (`Session::combining`) takes the rest of a selection that comes file by file, wherever the focus goes and in whichever window its tab is; files for a tab that is moving wait in `Session::held` until one window owns it; several files at once go to the front window. The page is free again after 10 seconds without a file. It keeps these rows in name order until the user moves one. Processes that reach no app count their files together and show one message (`startup::not_added`). |
| Assistant | `assistant::runtime::Assistant` owns separate panel and external MCP opt-ins and teardown. `assistant::scope::Scopes` binds access. `assistant::bridge::Bridge` posts to the UI thread. Check `assistant::workspace::Guard` against the live tab when applying the command. |
| Update | `updates::Updates` owns release state and verification work. `application::update::Owner` presents it and coordinates install with session preservation and shutdown. Route restart through the existing close checks. `application::update::page_ready` is the one milestone of a usable start; on macOS the replaced version is kept until then. On Linux `updates/linux.rs` starts `evb-update-helper` through polkit; `evb_updater::linux` owns what root checks and what it answers. A copy that is not installed from its deb offers the download page (`Updates::by_hand`). |

**Gaps**
- A running Optimize job travels between visible and hidden dialogs. Keep its run in the viewer and let the panel observe it.
- Scan Cleanup has a keyboard reset path separate from its visible confirmation. Both should invoke the same confirmation in `viewport::scan::controls`.

## Review checks

- Split a view, edit in one and undo in the other. Verify independent positions and a single edit timeline.
- Deliver an old result after a switch, reorder, cancellation or close. Check both rejection and resource release.
- Compare the first and settled frames, including hit targets. Exercise release outside, Escape, keyboard activation and reduced motion.
- Save while another edit arrives, then restore. Verify the destination, remaining dirty work and recovery separately.
