import { describe, expect, it } from 'vitest';
import {
    DEFAULT_DOCUMENT_THUMBNAIL_ASPECT_RATIO,
    DOCUMENT_THUMBNAIL_SCROLL_SEGMENT_MAX_HEIGHT,
    DocumentThumbnailLayout,
    resolveDocumentThumbnailAspectRatio,
} from '@app/modules/document-viewer/thumbnails/documentThumbnailLayout';

describe('DocumentThumbnailLayout', () => {
    it('reserves a label column for landscape pages and follows the taller preview when widened', () => {
        const layout = new DocumentThumbnailLayout({
            pageCount: 50,
            renderWidth: 70,
            aspectRatio: 0.5,
            minimumRowHeight: 84,
            itemChromeHeight: 20,
        });
        expect(layout.getPageHeight(1)).toBe(84);
        expect(layout.getPageTop(2)).toBe(92);
        layout.reset({ pageCount: 50, renderWidth: 160 });
        expect(layout.getPageHeight(1)).toBe(100);
        expect(layout.getPageTop(2)).toBe(108);
        expect(layout.resolvePageAtScrollOffsetInSegment(108, 0)).toBe(2);
    });

    it('takes the shape most sampled pages share and keeps tall pages in the portrait slot', () => {
        const spread = {
            widthPoints: 793,
            heightPoints: 566,
        };
        const cover = {
            widthPoints: 396,
            heightPoints: 566,
        };
        expect(resolveDocumentThumbnailAspectRatio([cover, spread, spread])).toBeCloseTo(566 / 793);
        expect(
            resolveDocumentThumbnailAspectRatio([
                {
                    widthPoints: 200,
                    heightPoints: 800,
                },
            ]),
        ).toBe(DEFAULT_DOCUMENT_THUMBNAIL_ASPECT_RATIO);
        expect(
            resolveDocumentThumbnailAspectRatio([
                {
                    widthPoints: 1000,
                    heightPoints: 100,
                },
            ]),
        ).toBe(0.5);
        expect(resolveDocumentThumbnailAspectRatio([])).toBe(DEFAULT_DOCUMENT_THUMBNAIL_ASPECT_RATIO);
    });

    it('virtualizes a million-page document without page-sized geometry', () => {
        const layout = new DocumentThumbnailLayout({
            pageCount: 1_000_000,
            renderWidth: 160,
        });
        const segmentIndex = layout.getScrollSegmentIndexForPage(999_900);
        const range = layout.resolveVirtualRangeInScrollSegment(
            layout.getPageTopInScrollSegment(999_900, segmentIndex),
            800,
            700,
            segmentIndex,
        );
        expect(range.startPage).toBeLessThanOrEqual(999_900);
        expect(range.endPage).toBeGreaterThanOrEqual(999_900);
        expect(range.endPage - range.startPage).toBeLessThan(20);
        expect(layout.getPageHeight(1_000_000)).toBe(257);
        expect(layout.getPageTop(1_000_000)).toBe(264_999_735);
    });

    it('keeps wide-column physical segments bounded and reaches the last page', () => {
        const pageCount = 138_000;
        const layout = new DocumentThumbnailLayout({
            pageCount,
            renderWidth: 520,
        });
        expect(layout.getScrollSegmentCount()).toBeGreaterThan(1);
        expect(layout.getScrollSegment(0).endPage).toBeLessThan(16_384);
        let previousEnd = 0;
        for (let index = 0; index < layout.getScrollSegmentCount(); index += 1) {
            const segment = layout.getScrollSegment(index);
            expect(segment.startPage).toBe(previousEnd + 1);
            expect(segment.height).toBeLessThanOrEqual(DOCUMENT_THUMBNAIL_SCROLL_SEGMENT_MAX_HEIGHT);
            expect(layout.resolvePageAtScrollOffsetInSegment(0, index)).toBe(segment.startPage);
            expect(layout.resolvePageAtScrollOffsetInSegment(segment.height, index)).toBe(segment.endPage);
            expect(layout.getPageTopInScrollSegment(segment.endPage, index) + layout.getPageHeight(segment.endPage)).toBe(segment.height);
            previousEnd = segment.endPage;
        }
        expect(previousEnd).toBe(pageCount);
    });

    it('returns adjacent segment transitions at physical scroll boundaries', () => {
        const layout = new DocumentThumbnailLayout({
            pageCount: 40_000,
            renderWidth: 160,
        });
        const first = layout.getScrollSegment(0);
        expect(layout.resolveScrollSegmentTransition(first.height, first.height - 12, 600, 0)).toEqual({
            segmentIndex: 1,
            scrollTop: 0,
        });
        expect(layout.resolveScrollSegmentTransition(0, 12, 600, 1)).toEqual({
            segmentIndex: 0,
            scrollTop: first.height - 600,
        });
    });

    it('finds exact row boundaries after resizing and replacing a document', () => {
        const layout = new DocumentThumbnailLayout({
            pageCount: 500,
            renderWidth: 120,
        });
        layout.reset({
            pageCount: 500,
            renderWidth: 180,
        });
        expect(layout.resolvePageAtScrollOffsetInSegment(layout.getPageTop(220) + 42, 0)).toBe(220);
        layout.reset({
            pageCount: 3,
            renderWidth: 100,
        });
        expect(layout.resolvePageAtScrollOffsetInSegment(layout.getPageTop(2), 0)).toBe(2);
        expect(layout.resolvePageAtScrollOffsetInSegment(Number.MAX_SAFE_INTEGER, 0)).toBe(3);
        layout.reset({
            pageCount: 0,
            renderWidth: 100,
        });
        expect(layout.getTotalHeight()).toBe(0);
        expect(layout.resolveVirtualRangeInScrollSegment(0, 800, 700, 0)).toEqual({
            startPage: 0,
            endPage: -1,
        });
    });
});
