import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { describe, expect, it } from 'vitest';
import { commitPdfLoadedOpeningPageGeometry } from '@app/modules/pdf-viewer/runtime/lifecycle/commitPdfLoadedOpeningPageGeometry';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import type { IDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';

function createHarness(surfaceDocumentId = '/tmp/scan.pdf') {
    const source = {
        kind: 'path',
        path: requireDocumentRef('/tmp/scan.pdf'),
        size: 28_000_000,
    } as const;
    const surface = createDocumentOpenSurfaceSession();
    const generation = surface.begin({
        documentId: surfaceDocumentId,
        documentRevision: 'open:4',
    });
    // This lifecycle unit reads only the open surface from the viewer runtime.
    const authority = { openSurface: surface } as IDocumentViewerRuntime;
    const input = {
        expectedGeneration: generation,
        documentId: '/tmp/scan.pdf',
        metricSource: source,
        currentSource: source,
        pageNumber: requirePageNumber(1),
        currentPage: 1,
        pageCount: 431,
        pageMetrics: Array.from({ length: 431 }, () => ({
            width: 860,
            height: 1112.94,
            rotation: 0,
            userUnit: 1,
        })),
    };
    return {
        authority,
        input,
        /** The page frame the open surface shows before the first raster. */
        openingPageGeometry: () => surface.snapshot.value.openingPageGeometry,
        source,
    };
}

describe('commitPdfLoadedOpeningPageGeometry', () => {
    it('commits authoritative loaded PDF geometry to the current empty-surface generation', () => {
        const harness = createHarness();

        expect(commitPdfLoadedOpeningPageGeometry(harness.authority, harness.input)).toBe(true);
        expect(harness.openingPageGeometry()).toMatchObject({
            documentId: '/tmp/scan.pdf',
            pageNumber: 1,
            pageCount: 431,
            width: 860,
            height: 1112.94,
            rotation: 0,
        });
    });

    it('retains the complete displayed page table for Fit Width, including rotation and UserUnit', () => {
        const harness = createHarness();
        harness.input.pageMetrics[300] = {
            width: 725,
            height: 1100,
            rotation: 90,
            userUnit: 1.25,
        };
        harness.input.pageMetrics[430] = {
            width: 900,
            height: 1200,
            rotation: 0,
            userUnit: 1,
        };

        expect(commitPdfLoadedOpeningPageGeometry(harness.authority, harness.input)).toBe(true);
        expect(harness.openingPageGeometry()).toMatchObject({
            widestPageWidth: 900,
            tallestPageHeight: 1200,
        });
        expect(harness.openingPageGeometry()?.pages?.[300]).toEqual({
            widthPoints: 880,
            heightPoints: 580,
            rotation: 90,
            userUnit: 1.25,
        });
    });

    it('rejects a path descriptor whose size revision changed', () => {
        const harness = createHarness();

        expect(
            commitPdfLoadedOpeningPageGeometry(harness.authority, {
                ...harness.input,
                currentSource: {
                    ...harness.source,
                    size: harness.source.size + 1,
                },
            }),
        ).toBe(false);
        expect(harness.openingPageGeometry()).toBeNull();
    });
});
