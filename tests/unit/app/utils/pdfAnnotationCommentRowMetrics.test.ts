import { describe, expect, it } from 'vitest';
import {
    ANNOTATION_COMMENT_REPLY_CHARS_PER_LINE,
    ANNOTATION_COMMENT_REPLY_TEXT_LINE_HEIGHT_REM,
    resolveAnnotationCommentRowMetrics,
} from '@app/modules/pdf-viewer/engine/pdfAnnotationCommentRowMetrics';
import { BASE_ROOT_FONT_SIZE_PX } from '@app/utils/rootFontSize';

function rootFontSizeFor(scale: number) {
    return BASE_ROOT_FONT_SIZE_PX * scale;
}

describe('annotation comment row metrics', () => {
    it.each([0.85, 1.25])('makes the row box and the stride agree at scale %s', (scale) => {
        const metrics = resolveAnnotationCommentRowMetrics(rootFontSizeFor(scale));

        // The virtual stride is what the list scrolls by; the row box is what the
        // user sees. Any difference is exactly the overlap or gap of issue #99.
        expect(metrics.rowHeightPx + metrics.rowGapPx).toBe(metrics.rowStridePx);
    });

    it('reserves additional lines for wrapped and multiline replies', () => {
        const oneLine = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX, [{ contents: 'reply' }]);
        const longReply = 'x'.repeat(ANNOTATION_COMMENT_REPLY_CHARS_PER_LINE + 1);
        const wrapped = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX, [{ contents: longReply }]);
        const multiline = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX, [{ contents: 'first\nsecond' }]);
        const extraLinePx = Math.round(ANNOTATION_COMMENT_REPLY_TEXT_LINE_HEIGHT_REM * BASE_ROOT_FONT_SIZE_PX);

        expect(wrapped.rowStridePx).toBe(oneLine.rowStridePx + extraLinePx);
        expect(multiline.rowStridePx).toBe(oneLine.rowStridePx + extraLinePx);
        expect(wrapped.rowHeightPx + wrapped.rowGapPx).toBe(wrapped.rowStridePx);
    });

    it.each([Number.NaN, -12])('falls back to the base root font size for %s', (rootFontSizePx) => {
        expect(resolveAnnotationCommentRowMetrics(rootFontSizePx)).toStrictEqual(
            resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX),
        );
    });

    it('keeps a usable row box at absurdly small root font sizes', () => {
        const metrics = resolveAnnotationCommentRowMetrics(0.05);

        expect(metrics.rowHeightPx).toBeGreaterThan(0);
        expect(metrics.rowGapPx).toBeGreaterThan(0);
        expect(metrics.rowHeightPx + metrics.rowGapPx).toBe(metrics.rowStridePx);
    });
});
