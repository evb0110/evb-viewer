# ADR 0003: notes are /Text annotations

- Status: accepted (2026-08-30)
- Evidence: issue #151; `native/pdf-page-ops/src/annotations.rs` (note
  writes and marker rewrites);
  `native/pdf-page-ops/src/annotation_parse.rs`

## Context

EVB writes a note as a FreeText annotation with a blank appearance stream, a
marker rect no larger than 0.02 pt, and a Popup child. The shape exists only
because pdf.js's Popup reads `/Contents` from its parent, and a FreeText parent
would otherwise paint the note text on the canvas. Foreign viewers show
nothing where the note is: no icon, an invisible FreeText, and a Popup whose
parent has no visible marker. The 0.02 threshold and the blank-AP rules leak
into the store, the writer, the postconditions, and the e2e proofs.

ADR 0002 removes the reason. Once the annotation editor layer draws every
editable annotation from the canonical annotation store and the renderer skips
them, pdf.js's Popup behavior no longer constrains what the writer emits.

## Decision

A note is written as a `/Text` annotation (the PDF sticky note) with an icon
name, `/Contents`, `/T`, `/CreationDate`, `/M`, a rect the size of the icon,
and a Popup child. The writer never emits a FreeText for a note.

The reader accepts both forms. A FreeText+Popup marker that matches the old
policy (blank AP, marker rect at or below the threshold) is read as a note. The
writer rewrites such a marker as a `/Text` annotation the first time the user
edits that note; untouched markers stay as they are so a save changes nothing
the user did not touch.

## Consequences

- Acrobat Reader and macOS Preview show a note icon where EVB placed a note,
  which is the interop target of ADR 0002.
- The blank-AP stream, the marker threshold, and the pdf.js Popup workaround
  leave the writer once the reader-side recognition of old markers is the only
  remaining use of the threshold. That recognition may be deleted when no file
  from before this decision matters, which for an alpha with a small user
  circle is a judgment call the owner makes, not a scheduled removal.
- The `/Text` icon name is a writer default, not a canonical property; the
  editor does not offer icon choice.
- New notes and rewritten legacy markers in PDF 2.0 or later carry a normal
  Note-icon appearance.

## Legacy marker recognition

The old form existed because pdf.js's Popup reads `/Contents` from its parent:
a FreeText parent needed the note text in `/Contents` for the Popup, and a blank
appearance stream so that text did not paint on the page. The reader still
recognizes that form:

- `annotation_parse.rs` owns the threshold and `is_free_text_note_marker`.
  A FreeText with a linked Popup is a marker only when its normal appearance
  (`/AP /N`) is a stream known to be empty and its PDF rect normalizes to valid
  in-bounds page coordinates whose width and height are greater than zero and
  at most 0.02 (inclusive, with a `f64::EPSILON * 16` rounding tolerance).
  Nothing else may hold the constant. Larger or visible third-party FreeText
  annotations stay FreeText content.
- Old saves left `\u200B` or `\uFEFF` in `/Contents`. The canonical ingestion
  boundary (`annotationEntity.ts`) strips both before text enters the store, so
  an invisible character never counts as note text.
- Note text becomes empty only through an explicit newer `setNoteText(id, '')`
  command.

## Revisit when

- pdf.js is asked to draw notes again (it is not, per ADR 0002).
- Users need icon choice or a note appearance that `/Text` cannot express.
