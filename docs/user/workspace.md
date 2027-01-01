# Working with documents

On **Start**, open a PDF, DjVu file or image, or choose an entry under
**Recent Files**. Use **+** to open another Start tab. **Combine Files**
lets you put files in order before creating a single PDF.

## Find a command

On desktop, use the application menus. In a wide browser, the menus sit beside
the file tabs. In a smaller window or a split view, look under **Menu**.

| To do this                                                 | Open           |
| ---------------------------------------------------------- | -------------- |
| Save a copy, print or export a document                    | **File**       |
| Undo an edit, work with the clipboard or find text         | **Edit**       |
| Insert, rotate, extract or delete PDF pages                | **Pages**      |
| Change zoom, page layout or rotation while reading         | **View**       |
| Open the Annotations panel, add a note, or insert an image | **Annotate**   |
| Clean up a scan, recognize text or review it               | **Scan & OCR** |
| Switch or move tabs, merge windows, or open Task Manager   | **Window**     |
| Open the guide, shortcuts, logs, or updates                | **Help**       |

Highlight and drawing tools live in the Annotations sidebar and toolbar. On
macOS, **About EVB Viewer** and **Check for Updates** sit in the application
menu instead of **Help**.

With a document open, choose **More tools** (the three dots) to search for a
command. Try typing `Word` to export a document. Press **Down** to move to a
result, then **Enter** to choose it. **Esc** clears a search before it closes
the menu. To search the document itself, choose **Find** on the toolbar or
press Command-F on macOS or Ctrl-F on Windows and Linux.

On a phone, use **Menu** beside the filename to switch files, combine documents
or open Settings. **More tools** groups commands for the current document.
Tap the page number to jump to a page. On Android, **Share PDF** opens the system
share sheet for a PDF.

## Work with pages

Open the sidebar and choose **Pages**. The page you are reading is highlighted.
A check mark shows which pages you have selected for an operation. The number
identifies a page by its position in the file. If the PDF also defines a
different page label, such as _iv_, or a bookmark title, you can see it beside
the thumbnail.

Click a thumbnail to go to a page. Shift-click to select a range, or hold Shift
and press an arrow key in the page list. Command-click on macOS or Ctrl-click on
Windows and Linux to add or remove individual pages.
To change the PDF, select the pages and choose a command under **Pages**.
To turn a sideways page just for reading, choose **View → Rotate View Clockwise**.

## Split the workspace

On desktop, choose **Split view** on the toolbar or under **More tools**.
Choose **Side by side** or **One above the other** for another view of the
current document (or an empty pane when no document is open). Change an
existing split's orientation with **Switch to side by side** or **Switch to
one above the other**. Under **Open on the other side**, choose **Open File...**,
**New Whiteboard**, or an existing tab.

In the browser app, choose **Split view** at the end of the tab row. Pick a
direction first and then choose **Another view of this PDF**, **Open File**,
**New Whiteboard**, or another tab. Linked views of the same PDF share edits
and keep their own reading positions.

You can also drag a tab to an edge of the page. The shaded area shows where
the pane will appear. Drag the current PDF to its own edge for a second view,
or drag a different tab there to move it. Drop on another pane's tab row to
move the tab there. Press Escape to cancel a drag.

Each pane has its own tabs. The shared toolbar acts on the active pane.
Double-click a tab to maximize its pane and double-click again to restore the
layout. You can also use **View → Maximize Pane** (Command-Shift-Return on
macOS, Ctrl+Shift+Enter on Windows and Linux). On desktop, choose
**Split view → Close this side** to close the active pane while keeping its
unique tabs open on the surviving side, or **Split view → Join all panes** to
return to one tab row at once. In the browser app, choose **Split view → Join
all panes**. Each document stays open once; redundant linked views close, and
if two views show the same PDF, join from the view you want to keep.

Drawing with a pen tablet such as a Wacom is covered in
[pen tablets](pen-tablets.md).

## Make a scan searchable

1. Choose **Scan & OCR → Recognize text (OCR)**, or search for `OCR` in **More tools**.
2. Choose **Pages**. Try the current page first, or enter a range such as `1-5, 8`.
3. In **Languages**, select the languages on the page. The primary language guides reading order. Choose **Done** to return.
4. Choose what to do with **Existing text**. In **Options**, you can change the recognition mode, preprocessing and text layout.
5. Choose **Start OCR** or **Download & start OCR**. Review the result under **Scan & OCR → Review text** and save your changes.

See [formats and languages](formats-and-languages.md) for available language
packs and browser limits.

## Save and customize

A dot on a tab marks unsaved changes. Choose **Save** to write them or **Save As**
to keep a separate copy. If a save would remove password protection, check the
warning before continuing.

Open **Settings** and type in **Search settings** to narrow the page to matching
sections. **General** controls appearance and language. **Viewer Defaults** sets
the initial view and whether to remember your place. **Saving** controls file
size on Save As and the password warning. **Performance** also says whether
background tabs keep their memory. Expand **Keyboard Shortcuts** to see
the shortcuts available on your device.

**Updates** (on direct-download desktop builds) checks for and installs new
releases. Nightly builds are currently available only for Apple silicon Macs.
On those Macs, enable **Get Nightly versions** to receive Nightly builds.
They show a **Nightly** badge beside the version in **Settings**, and a newer
Stable release can overtake Nightly. Turning off **Get Nightly versions**
never downgrades the installed app. Microsoft Store builds update through
Microsoft Store.

## Screen readers and keyboard access

The native desktop app exposes its menus, toolbar, sidebar, Settings, dialogs,
status announcements, and visible PDF pages through each system's accessibility
interface (VoiceOver on macOS, Narrator and NVDA on Windows, and Orca on Linux).
For tagged PDFs, the page tree exposes headings, links, figures with alt text,
and text runs; for untagged PDFs, it exposes text runs in reading order. Page
annotations are exposed after the page text as well as in the Annotations
sidebar. Screen readers can select text ranges on PDF and DjVu pages with text.
On Windows, system contrast themes are followed automatically.

In Scan Cleanup (**Fix this page**), focus a handle and use the arrow keys to
move it. Hold Shift to move it farther.

Current limitations:

- **Live speech testing is still in progress.** Automated accessibility tree
  checks pass, but end-to-end speech output across VoiceOver, Narrator, NVDA,
  and Orca has not yet been fully verified by hand.
- **Scanned pages without OCR have no text.** Run **Scan & OCR → Recognize text
  (OCR)** first so a screen reader can read image-only scans.
- **High-contrast and text-size overrides.** High-contrast themes on macOS and
  Linux and OS text-size overrides are not yet followed automatically; use
  **Interface scale** in Settings to adjust UI size.
