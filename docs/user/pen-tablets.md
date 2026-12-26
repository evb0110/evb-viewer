# Pen tablets

**Pen tablet mode** tunes annotation for Wacom and other pen tablets on macOS,
Windows and Linux.

## Pen tablet mode

Turn it on in the Annotations sidebar, under **View → Pen Tablet Mode**, in
Settings under **Pen tablet**, or with Command-Shift-D on macOS (Ctrl+Shift+D
on Windows and Linux). While it is on:

- **Tools stay on.** A tool stays selected after each mark, including Note.
  Press Escape or pick another tool to stop.
- **The pen and the mouse do different things.** With Draw, a shape, Text or
  Note selected, the pen uses the tool and draws across existing ink, while the
  mouse selects and moves annotations. You do not have to switch to Select
  between strokes.
- **A ring shows the stroke** under a hovering pen while the Draw tool is on.
- **The pen erases.** Hold the pen's side button, or turn the pen over to its
  eraser if it has one, and move across strokes and shapes. They fade as you
  touch them and are removed together when you lift, as one step that **Undo**
  restores. The side button erases while Draw or a shape tool is on.

Ink strokes use the fixed width selected in the Annotations sidebar. Pen
pressure sensitivity is not supported in the native desktop app, and there is
no Pen pressure setting in Settings.

## Whiteboard

**View → New Whiteboard** (Command-Shift-B on macOS, Ctrl+Shift+B on Windows
and Linux), or **New Whiteboard** in the Annotations sidebar, opens a blank A4
page in a new pane to the right of the document you are reading. With no
document open, it opens in the current tab. To move the board to another side
on desktop, drag its tab to the left, right, top or bottom edge of the pane (in
the web app, you can also pick a direction under **Split view** first).
Double-click the board's tab to work on it alone and double-click again to
bring the other panes back.

- The whiteboard opens with **Draw** selected, and every tool stays on after
  each mark, as in pen tablet mode. Open the sidebar for the other tools,
  colors and thickness.
- **Add page** in the Annotations sidebar adds a blank page at the end and
  shows it.
- **Maximize Pane** (Command-Shift-Return on macOS, Ctrl+Shift+Enter on Windows
  and Linux) shows the whiteboard alone; press it again to see the document
  beside it.
- Closing the whiteboard saves it without asking. On the desktop app it is
  kept as `Whiteboard <date> <time>.pdf` in the `Whiteboards` folder of the
  app's data folder and appears under Recent files. In the web app it is kept
  in the browser's storage. Use **Save As** to keep a copy anywhere else; the
  copy is an ordinary PDF.

## Setting up the tablet

The tablet's own settings decide what its buttons send, and they can be set for
EVB Viewer alone. In Wacom Center (or Wacom Tablet Properties on Windows), add
EVB Viewer as an application and set:

| Control           | Setting                                           | Effect in EVB Viewer         |
| ----------------- | ------------------------------------------------- | ---------------------------- |
| Lower side button | Right click                                       | Erase while held             |
| Upper side button | Pan/Scroll                                        | Scroll the page with the pen |
| ExpressKey        | Keystroke Command-Z (Ctrl+Z)                      | Undo                         |
| ExpressKey        | Keystroke Command-Shift-Z (Ctrl+Y)                | Redo                         |
| ExpressKey        | Keystroke Command-Shift-D (Ctrl+Shift+D)          | Pen tablet mode on or off    |
| ExpressKey        | Keystroke Command-Shift-Return (Ctrl+Shift+Enter) | Maximize or restore the pane |
| ExpressKey        | Keystroke Command-Shift-B (Ctrl+Shift+B)          | New whiteboard               |

On Windows, keep **Use Windows Ink** on for the pen in the tablet settings.
Without it the pen reports itself as a mouse, so in pen tablet mode it selects
instead of drawing.

A screenless tablet maps its whole surface to the screen by default. Mapping it
to the part of the screen that shows the document, in the tablet's mapping
settings, gives finer control.
