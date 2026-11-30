# Viewer behavior contract

Status: accepted under the owner's delegated decisions, 2026-09-20. Agents use
these statements as expectations and report implementation or evidence gaps.
A later change to a statement, an exception, or a tolerance needs owner
authorization; routine fixes must not rewrite the oracle to match the code.

This is the list of things that must be true for a person using the viewer. It
is written in user terms so it can be checked without reading the
implementation. Real-app tests, the dev-build monitor and later the explorer take
their expectations from here. See [fix evidence](../internal/agents/fix-evidence.md).

## Definitions

- **Applicability.** Every statement names when it applies. Outside that
  condition it is reported as not applicable, never as passed.
- **Settled.** No input for 500 ms, no pending navigation, and the app's
  navigation-idle signal observed. Settling has its own timeout: a viewer that
  does not settle within 10 s has failed, and checking is not skipped. UI
  readiness and page rendering completion are separate conditions.
- **Units.** CSS pixels of the unobscured document viewport: the pane area not
  covered by toolbars, sidebars or overlay scrollbars. Allow 1 px for device
  pixel rounding.
- **Document coordinates** are positions normalized to a page box after its
  rotation and crop. **Screen coordinates** are positions in the window.
- **Two-observation statements** compare two settled observations and need the
  checker to remember the previous one.

## Reading position

**R1. The page indicator names a visible page.** Settled: the page number
rendered in the toolbar is a page that intersects the viewport by at least a
quarter of the smaller of page height and viewport height. In facing mode either
page of a visible spread qualifies. When the current indicator page remains
fully visible, retain it to prevent counter jitter. Otherwise choose the
qualifying page with the greatest visible-area fraction; equal fractions,
including an equal facing spread, choose the lower document page number.

**R2. A deliberate navigation wins.** A click or key press on a navigation
target (toolbar page controls, a thumbnail, an outline or bookmark row, an
annotation row, a search result) is acknowledged within 1 s and the destination
is visible and aligned as that control defines once settled. Work that started
before the navigation cannot move the viewport afterwards, including the
inertial tail of a wheel gesture. A new deliberate gesture after the navigation
may move it. Latency bounds are stated per fixture and environment. Synthetic
wheel events do not prove coverage of native macOS inertia; that needs a
recorded hands-on check. On a designated 2,000-page scanned-book acceptance
fixture, the acknowledgement includes a destination page shell or explicit
loading/error feedback within 1 s; the destination is visible and aligned by
the existing 10-second settled deadline. These are EVB product targets, not a
PDF-rendering service-level guarantee.

**R3. Zoom, resize and sidebars keep the place.** Two observations. Across a
toolbar zoom, a window or pane resize, a sidebar open or close, and a split, the
document point at the operation's anchor stays at the anchor, within the
measured rounding tolerance of that operation. Toolbar zoom anchors the viewport
center; pointer zoom anchors the pointer; rotation maps the anchor through the
page transform. Window and pane resize, sidebar open or close, and split changes
anchor at the unobscured viewport center before the operation: preserve the
nearest page and the normalized page point at that center after relayout. If no
page point can be captured, clamp to the nearest document boundary. A fit
mode re-fits and keeps the same page and center-relative point where the geometry
permits.

**R4. The reader chooses whether closed documents remember their place.**
“Reopen documents where I left off” is off by default. Opening a document that
is no longer open starts at page 1, unrotated, with the configured default zoom
and view mode, through every opening entry point. When the reader enables the
setting, an unchanged document reopens at its remembered page, view rotation,
zoom mode and view mode.
Reading state is recorded on close in either setting, so enabling it also works
for documents closed earlier. Restoring an open workspace after a relaunch or
crash, moving a tab between windows, and reopening the same tab's document after
a save always keep their place, regardless of this setting. Those documents were
never closed. An explicit reset is not a restore.

**R5. Document length does not slow reading.** Scrolling by wheel, keys or
scrollbar, and the toolbar page controls, do work bounded by the pages they show,
not by the page count or the distance travelled. The window keeps painting while
the reader scrolls a 21,601-page document end to end at any zoom, and R1 holds
once each gesture settles. Frame-time bounds are stated per fixture and
environment. Added 2026-10-21 on the owner's request.

**R6. Back and Forward retrace the reader's jumps.** Applies to each view of an
open PDF or DjVu document. A tab and each side of a split (T4) keep separate
histories, and a new split view starts with none. A row is one page in
single-page layout and one spread in a facing layout. An explicit jump (an
internal link, an outline or bookmark row, a thumbnail, a search result, a jump
to an annotation) remembers the place it left whenever it lands on another row;
search results stepped through in under 1 s each remember only where the
stepping began. Any other movement (wheel, scrollbar, keys, the toolbar page
controls) remembers the place it left once the view rests for 1 s at least
three rows from where it last rested; Back can already return to that resting
place before the 1 s wait finishes. Shorter moves only advance that resting
place, so reading straight through remembers nothing. Back returns to the most
recent remembered place on another row, at the same point of the page in the
same part of the viewport where the current geometry permits, and Forward
returns to where Back was pressed. Both
are deliberate navigations (R2), and each is enabled exactly when it has
somewhere to go (I1). Going Back or Forward remembers nothing new, a newly
remembered place clears Forward, and a step the reader's own scrolling
interrupts before it lands leaves the history as it was. Zoom, rotation and
layout are not part of a place. Each direction holds 50 places and drops the
oldest first. After pages are inserted, deleted or moved, remembered places
follow their pages, and places on deleted pages are dropped. Opening another
document in the view empties its history; Save, Save As, undo and redo keep it.
History is never stored: closing the view, moving its tab to another window,
and relaunching or restoring the workspace start empty, whatever the R4
setting. Both commands are on the toolbar, or in More tools when the toolbar is
narrow (L4), and in the View menu. Desktop adds Cmd+[ and Cmd+] on macOS,
Alt+Left and Alt+Right elsewhere, and a mouse's back and forward buttons over
the document. In the browser workspace those keys and buttons stay with the
browser. Added 2026-11-30 on the owner's request (#1914).

## Layout

**L1. Fit modes.** Settled. Fit-width in continuous scroll: one scale for the
whole document, at which its widest page or spread fits, so there is no
horizontal scroll range on any page and the scale does not change while
scrolling ([ADR 0006](adr/0006-fit-width-fits-the-widest-page.md)). Fit-width in
paged mode: the current page or spread fits. Fit-height and fit-page: in paged
mode the current page or spread has no vertical scroll range.
Margins and a classic scrollbar's width are part of the available area.

**L2. No unexplained blank surface.** Settled: every page intersecting the
viewport is rendered, or shows explicit loading or error feedback. A genuinely
blank page is valid, so this asserts render readiness, not pixel content. Time
bounds use a designated 2,000-page scanned-book acceptance fixture: by the
existing 10-second settled deadline, every intersecting page is rendered or shows
explicit loading or error feedback. The deadline is an EVB product target, not
an industry guarantee.

**L3. Layout corrections keep the reading anchor.** Page geometry may be
discovered progressively, so document height may change. While it does, the
visible reading anchor of R3 does not move.

**L4. Chrome stays reachable.** At the supported 900 x 700 app-window
baseline and at effective UI scales from 0.85 through 1.25 (auto is 0.85–1.00;
the named presets are 0.90, 1.00, 1.10 and 1.25), essential controls are
reachable directly or through an overflow menu, text may truncate with an
ellipsis but is not cut mid-glyph, and a resize sash is reachable while its panel
is open. A smaller window is outside the supported contract until the runtime
declares and enforces a minimum for it.

**L5. A phone gets a phone layout.** Applies to the browser workspace on a touch
screen whose viewport is narrower than 640 CSS px. The prerendered first paint
already has the settled toolbar, tab bar and Start geometry: no control appears,
moves or vanishes when the app starts. Each pane scrolls in one container; no
list scrolls inside a page that also scrolls. A two-finger pinch zooms the
document by the fingers' span ratio and never the page, whose visual viewport
scale stays 1. Pulling past the top of a pane does not reload the app.

**L6. Zoom keeps vector content sharp.** Settled, after a zoom or scroll, on a
page whose whole-page raster the settled canvas cap reduced: the visible part
of the page, with a margin, is painted at the viewer's output scale when that
fits the performance tier's detail budget. When it does not, the margin
shrinks, down to none, and the part is painted at the density the budget
allows. The whole-page raster alone is shown only when that density is not
more than 1/0.9 (about 1.11) times its own. Pages capped at their source
resolution by a raster display profile are exempt. During a gesture a
lower-resolution stretch of the committed raster is allowed. Added 2026-10-25
on the owner's request.

## Annotations

**A1. Marks stay on their content.** Two observations: an annotation's position
normalized to its page box does not change across scroll, zoom, resize, rotation
and tab switches unless it was edited. One observation: its box intersects its
own page's box and its center lies within that box expanded by 24 px. Strokes,
decorations and shapes drawn past the page edge may extend outside.

**A2. A note window follows its anchor.** The anchor is the annotation's own
marker where one is drawn, otherwise its page. One observation, while the anchor
is on screen: an open note window covers no application chrome, meaning the
toolbar, a sidebar, the tab bar, the status bar or another pane, and it reaches
the pane it belongs to. Two observations: when the anchor is visible both times,
the window is not clamped to a pane edge and the reader did not move it, the
window moved by the same screen delta as its anchor, scaled by any zoom change.
While the anchor page intersects the pane, keep the whole note inside that
pane with its controls usable. Follow its page-relative position and clamp it
to the nearest pane edge when that position would leave the pane, including
when the marker scrolls offscreen. When the anchor page leaves the pane, hide
the note while retaining its open state; show it again when that page returns. A hidden note
does not appear over an unrelated page.

**A3. Destructive actions hit only their target.** Deleting or discarding acts
on the item the user chose, with per-type semantics: discarding a note attached
to a highlight keeps the highlight unless the user chose to remove both. Undo
restores the last undoable transaction in its scope.

**A4. What is drawn can be saved.** For advertised editable formats and
documents that permit it, any annotation the UI let the user create can be
saved. A failure names the problem, keeps the user's work, and allows correction
and retry; one annotation never blocks every later save.

**A5. Round trip.** After save and reopen, every supported annotation keeps its
type, page, geometry in document units within declared normalization, color,
text, author, replies and appearance. Unsupported foreign annotations are
preserved; that is checked on the saved data, not on screen.

**A6. Lists match the document.** The comments sidebar lists each supported
annotation once under the active filters, grouping and reply rules, and
activating a row navigates to it (R2).

## Input

**I1. Visible controls respond.** A trusted click on an enabled, hit-testable,
unobscured control is acknowledged within 1 s: its effect, visible progress, or
defined feedback when the action is a no-op. Acknowledgement and completion are
separate.

**I2. One active row per menu level.** A context menu level shows at most one
highlighted row, and Enter activates only an enabled highlighted row.

**I3. Selection survives highlights.** In text-selection mode, on selectable
text, starting a selection on top of a search or annotation highlight selects
the text under it, unless an explicit editing gesture takes precedence.

**I4. Long work says what it is doing.** While work the user started or is
waiting on runs longer than 1 s, its indicator names the current step and shows
movement at least every 5 s: a count, a fill or an elapsed clock. A count or
fill never moves backward within a step. When the user takes the next step of
the same work, such as starting a cleanup while its analysis runs, the indicator
keeps its place and shape. A failure names its cause in the user's language.
Added 2026-09-23 on the owner's request (#834).

## Documents and tabs

**T1. Tabs are isolated.** Work, failure or closing in one tab does not change
the page, zoom, annotations, or responsiveness of another.

**T2. Unsaved work is protected.** Closing a tab, a window or the app with
unsaved changes asks first. Changes to annotations, editor text and metadata
start a durable draft write in that document immediately. Changes in the same
task share one write; changes during a write are captured by the next one.
Editing, typing, undo and redo do not wait for storage. A crash or forced quit
recovers the last completed draft write and committed byte revision, including
after a computer restart; a change whose write has not completed can be lost.
A storage failure is reported and does not discard already stored work.

Save, close or quit preparation, page operations, OCR apply and moving a tab to
another window wait for the document's drafts. A Save still writes the edits
when their drafts could not be stored, and a Save whose file was written is
never reported failed because its drafts could not be updated afterwards. Page
operations also write pending annotations and metadata into the working bytes
before editing those bytes. Recovery keeps stored drafts until replay
completes; a failed replay does not replace them. Workspace layout recording
does not write drafts. Older recovery data and caches are not read; saved
documents remain supported.

**T3. Output is complete and usable.** A saved or exported file opens in this
viewer and in a stock reader, with all pages and the saved annotations.

Every write to the original, including Repair and Optimize, waits for the
decision whether it must be saved as a copy. A signed document or an
inconclusive structural analysis goes to Save As. A changed, unreadable or
locked original refuses with its own reason; an analysis failure never grants
permission to overwrite it.

Save takes four steps in this order. Commit: the captured edits become durable.
Check: the destination must match its baseline. Desktop compares size,
nanosecond modification time and file identity; browser file handles compare
size and millisecond modification time. Publish: write the committed bytes
through the platform's publication API. Acknowledge: the published revision
becomes the saved state. A touch or identical rewrite that changes the checked
metadata conflicts, with Save As offered. Desktop detects replacement even
with the same size and time. An in-place edit that restores the checked
metadata is not detected. Browser acknowledgement hashes one snapshot of the
written file and refuses if it holds other content.

An annotation edit accepted after the Save or Save As snapshot stays visible
and unsaved without failing that Save. A changed byte revision can still refuse
a stale operation. Failed publication keeps the committed working revision and
its unsaved state. Save As writes its chosen destination without the baseline
check, then the window shows the saved revision. When a document has drafts
but no private bytes and its original changed, Save As builds on the file as
it is now with those edits; the changed original stays untouched.

An inserted page with readable source labels keeps them. A page from an
unlabelled source joins the destination's label range.

A checked desktop Save keeps the PDF's path resolving to complete old or new
bytes on volumes with an atomic exchange: APFS, and Linux filesystems with
`RENAME_EXCHANGE` other than FAT and exFAT. Elsewhere (Windows, exFAT or FAT on
macOS, network volumes) the path can be missing briefly during the save, and
recovery restores it after a crash.

On ext4, NTFS or APFS paths where hard links are unsupported, save and recovery
can race another program recreating the destination pathname. That revision can
be overwritten. The person keeps EVB's complete saved or working revision;
displaced external bytes are restored or retained on a baseline mismatch.

After a crash or forced quit during a save, recovery puts the PDF back as it was
before that save, or keeps the save if it had finished, and acknowledges the
save only when the destination matches the recorded publication witness:
file identity, size and time on desktop, content in the browser. The baseline
check also applies to changes made while EVB was stopped.
Recovery leaves no file of its own beside the PDF. When a save, or recovery
after a crash, finds the PDF changed elsewhere after the save displaced it, the
version that was on disk just before that save stays beside the PDF as
"<name> (original).pdf", then "<name> (original 2).pdf" and on, never replacing
an existing file. A live save's refusal names that file, and every later open
of that PDF names it again and says to compare the two and keep one, until the
person dismisses that notice. While another program holds the PDF after a
crash, the document still opens with its recoverable work, and Save is
refused, saying another program is using the file, until it lets go. If the
person closes that document, reopens the PDF and saves it, that save stands and
nothing more is kept beside it. While another program holds open a file a
finished save left beside the PDF, reading and editing continue; Save is
refused the same way until it lets go, and the next save then removes the file.
When the document was closed first, the next start after the program lets go
removes it; EVB never deletes its own record of an unfinished save before that
save is finished. A save refused because the PDF is read-only or locked, or
because its folder cannot be written, says which, with an offer to Save As.

**T4. A split shows one document in two views.** Applies to a PDF split from
its tab with Split Right or Split Down; New Pane and a separately opened copy
of the same file are independent documents. The new view opens at the source
view's page, anchor and zoom, then keeps its own page, scroll position and zoom
through edits, undo and saves. An edit made in either view appears in every
view, undo in any view undoes the document's last transaction in all of them,
every view shows the same dirty state, and Save from any view writes the file
once with the edits captured for that Save; later edits stay unsaved. An
annotation is edited in one view at a time:
starting to edit it in another view first commits the open edit, as clicking
elsewhere does, and the other views show its current content without editing
it. Each view keeps its own annotation selection and active annotation tool.
Closing a view while another remains keeps the document open and asks
nothing; closing the last view is closing the document (T2). Opening another
file in a linked view detaches only that view. A view moved to another window
becomes an independent document there, and saves from both windows follow the
existing protection against a file changed elsewhere. Between linked views, T1
holds for page, zoom, scroll and responsiveness; annotations are shared. Added
2026-09-30 on the owner's request (#845).

**T5. An open shows one page shape.** Applies from the moment an open, a
restore or a drop claims a tab until its first page is painted, on every
platform and machine speed. The viewer area explains loading with a progress
indicator until the first page's size is known, then one page-shaped skeleton
at the size and place that page will have, then the page in that place. No
placeholder of another shape, no Start page and no other tab's surface appears in between,
and the sequence never goes back a step. Added 2026-10-01 on the owner's
request (#920).

**T6. The browser does what desktop does.** Applies to every operation the
desktop app performs on a document: opening, OCR, search, page operations,
annotation saves, combining, conversion and export. The browser workspace does
not refuse it, drop an input or stop it early because of a size, count or time
limit that desktop does not apply. A limit the browser engine itself cannot
pass, such as the wasm32 address space, ends the operation with a clear error
that names it, and the next operation still works. Desktop's cancellation is
offered for the same operations. Added 2026-11-01 on the owner's request to
remove the browser's artificial caps.

## Lifecycle

**C1. Closing is clean.** Closing a tab or window at any moment, including during
a fling, a render, a save or an OCR run, corrupts nothing, loses no accepted edit
and does not disturb other tabs. Cancellation feedback, an unsaved-changes prompt
and a genuine save error are allowed. An error toast or crashed-tab banner caused
only by cancelled work is not.

**C2. Diagnostics policy.** With well-formed documents, ordinary use produces no
console error and no unhandled rejection. Malformed input may produce
diagnostics. An allowlist entry matches a narrow signature and states its reason.

**C3. A failed tab recovers.** After a tab is isolated by a failure, opening a
known-good document in it or in a new tab works. Reopening the corrupt document
need not succeed.

**C4. A failure is told one way.** Something the user did that did not work,
or that the app could not do for them, is told once in a toast in the bottom
right: what failed, why, and for a defect an Error ID with Copy details and any
Retry. An expected outcome, such as a file that is gone, is a warning toast
with nothing to copy. No surface inserts a banner or an alert row for a
failure, so nothing on screen moves when one is told. A region whose own
content a failure took away (a page that did not render, a tab whose workspace
crashed, a list that could not load) says so inside that region's box, the way
an empty state does, and offers Retry there. A long job's status line, such as
a save or a scan cleanup run, may keep showing that it failed. An error in the
main process is told by the operation it failed, never again as a separate
report; one with no operation to tell it stays in the logs. Added 2026-10-02 on
the owner's request.

## Assistant

**AS1. A provider never holds the panel.** Applies while the assistant is
enabled and a document is open. The conversation and the composer stay on
screen whatever state a provider instance is in. An instance that is checking,
missing, signed out or failing says so in the panel with its own message and
offers Refresh, and within 15 seconds of a start or status check a provider
that does not answer is reported as not answering. Another instance remains
selectable and usable meanwhile. A reply that fails shows its message in place
of the reply, with Retry when retrying can help (C4: the reply is the region
the failure took away). Proposed 2026-11-12 with the provider-instance rewrite
([ADR 0008](adr/0008-assistant-runs-provider-instances.md)).

## Resolved contract questions

The former R1, R3, A2, L2/R2 and L4 questions are settled by the statements
above. A future change to one of those behaviors is a contract change and needs
owner approval.
