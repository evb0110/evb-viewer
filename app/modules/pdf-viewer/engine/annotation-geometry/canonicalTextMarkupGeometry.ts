import { clamp } from 'es-toolkit/math';
import type { IAnnotationMarkerRect } from '@app/types/annotations';
import { normalizeMarkerRectBounds } from '@app/modules/pdf-viewer/engine/annotation-geometry/pdfMarkerRect';
import { MIN_MARKER_RECT_SIZE } from '@app/modules/pdf-viewer/engine/annotation-geometry/toMarkerRectFromPdfRect';

/**
 * The one boundary where PDF text-markup geometry becomes canonical.
 *
 * Authored geometry and reopened geometry reach the save verifier from two
 * different worlds. Authored geometry is a list of page-normalized selection
 * boxes the store holds. Reopened geometry is a `/QuadPoints` array read back
 * from the saved file. The two only compare if a single documented mapping owns
 * every representational difference between them:
 *
 * - **Coordinate frame.** Canonical geometry is a page-display marker rect: the
 *   same frame `toMarkerRectFromPdfRect` produces and `toPdfRectFromMarkerRect`
 *   consumes, with the page's `/Rotate` already applied. That is the frame the
 *   overlay, the comment list and every other marker rect in this project use,
 *   so a rotated page needs no special case anywhere else. Both sides of the
 *   comparison therefore cross `toMarkerRectFromPdfRect` with the same page
 *   view box and the same rotation.
 * - **Corner order.** The PDF specification orders a quad's four points
 *   upper-left, upper-right, lower-left, lower-right. The Rust markup writer in
 *   `native/pdf-page-ops` emits that order while many external producers use
 *   other orders, and the Rust parser collapses each quad to its bounding box.
 *   Each quad is therefore converted to its min/max bounds before
 *   {@link toCanonicalTextMarkupRect} normalizes the rect, so any corner order
 *   yields one rect.
 * - **Float representation.** A quad round trip can lose float precision. The
 *   Rust writer serializes non-integer coordinates as 32-bit floats, and
 *   external writers including legacy PDF.js saves may round to two decimals of
 *   a PDF unit. Canonical coordinates are rounded to
 *   {@link CANONICAL_COORDINATE_STEP} so equal geometry compares equal.
 * - **Degenerate rects.** A selection fragment can be narrower than the
 *   overlay's minimum marker size, and the marker mapping widens it around its
 *   centre. The canonical rule applies that same widening — the one
 *   `MIN_MARKER_RECT_SIZE` the overlay uses, not a second copy of the number —
 *   idempotently, so a rect that already crossed the marker mapping is
 *   unchanged by crossing it again.
 *
 * The mapping is deliberately *not* a tolerance: it is a normal form, and both
 * sides pass through it. A highlight that actually moved changes its canonical
 * rect and still fails verification.
 */

/** Canonical coordinates are rounded to this many normalized units. */
const CANONICAL_COORDINATE_STEP = 1e-6;

function roundCanonicalCoordinate(value: number) {
    return Math.round(value / CANONICAL_COORDINATE_STEP) * CANONICAL_COORDINATE_STEP;
}

/**
 * Applies the canonical normal form to one page-display marker rect. The rule
 * is idempotent, so geometry that already passed through it — or through
 * `toMarkerRectFromPdfRect`, which widens degenerate rects the same way — is
 * unchanged by a second pass.
 */
export function toCanonicalTextMarkupRect(rect: IAnnotationMarkerRect | null | undefined): IAnnotationMarkerRect | null {
    if (!rect || ![rect.left, rect.top, rect.width, rect.height].every((value) => typeof value === 'number' && Number.isFinite(value))) {
        return null;
    }
    // Clamp into the page box first, then widen, so a degenerate rect on the
    // far page edge settles instead of oscillating between the two rules.
    const clamped = normalizeMarkerRectBounds(
        {
            left: rect.left,
            top: rect.top,
            right: rect.left + rect.width,
            bottom: rect.top + rect.height,
        },
        { clampSizeToRemaining: true },
    );
    if (!clamped) {
        return null;
    }
    let { left, top, width, height } = clamped;
    if (width < MIN_MARKER_RECT_SIZE) {
        left = clamp(left + width / 2 - MIN_MARKER_RECT_SIZE / 2, 0, 1 - MIN_MARKER_RECT_SIZE);
        width = MIN_MARKER_RECT_SIZE;
    }
    if (height < MIN_MARKER_RECT_SIZE) {
        top = clamp(top + height / 2 - MIN_MARKER_RECT_SIZE / 2, 0, 1 - MIN_MARKER_RECT_SIZE);
        height = MIN_MARKER_RECT_SIZE;
    }
    return {
        left: roundCanonicalCoordinate(left),
        top: roundCanonicalCoordinate(top),
        width: roundCanonicalCoordinate(width),
        height: roundCanonicalCoordinate(height),
    };
}

/** Applies the canonical normal form to authored marker geometry. */
export function toCanonicalTextMarkupGeometry(geometry: readonly IAnnotationMarkerRect[]) {
    return geometry.flatMap((rect) => {
        const canonical = toCanonicalTextMarkupRect(rect);
        return canonical ? [canonical] : [];
    });
}
