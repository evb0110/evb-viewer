// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import { createDocumentOpeningPageFrame } from '@app/modules/document-viewer/runtime/documentOpeningPageFrame';
import { DOCUMENT_PAGE_GUTTER_PX } from '@app/modules/document-viewer/layout/documentPageGutterPx';
import { createPageNavigationRequest } from '@app/modules/document-viewer/navigation/documentNavigationRequest';

const uniformPages = Array.from({ length: 431 }, () => ({
    widthPoints: 600,
    heightPoints: 800,
    rotation: 0,
    userUnit: 1,
}));

const pdfGeometry = Object.freeze({
    documentId: '/documents/scan.pdf',
    pageNumber: 1,
    pageCount: 431,
    width: 600,
    height: 800,
    rotation: 0,
    size: 28_000_000,
    modifiedAt: 42,
} as const);

function createAuthority(
    surface: ReturnType<typeof createDocumentOpenSurfaceSession>,
    viewport = {
        width: 1_000,
        height: 800,
    },
    readLayoutRevision?: () => number,
) {
    return createDocumentOpeningPageFrame({
        instanceId: 'chassis-test',
        openSurface: surface,
        ...(readLayoutRevision ? { readLayoutRevision } : {}),
        readPolicy: () => ({
            fitMode: 'width',
            viewMode: 'single',
            zoom: 1,
            zoomMode: 'fit-width',
            continuousScroll: true,
        }),
        readViewportSize: () => viewport,
    });
}

describe('documentOpeningPageFrame', () => {
    it('commits the exact PDF page shell synchronously from trusted geometry and the live chassis viewport', () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            pdfGeometry,
        );

        expect(createAuthority(surface).prepareOpeningPageFrame(generation)).toBe(true);
        expect(surface.snapshot.value).toMatchObject({
            generation,
            presentation: 'page-shell',
            openingPageFrame: {
                generation,
                pageNumber: 1,
                intentKey: 'fit-width:1',
                style: {
                    width: '960px',
                    height: '1280px',
                },
            },
        });
        expect(surface.snapshot.value.openingPageFrame?.ownerId).toMatch(/^document-viewer-runtime:/u);
    });

    it('places the shell of a restored reading point where the viewer will place that point', () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageNumber: 4,
                pages: uniformPages,
            },
            4,
        );
        surface.navigate(
            createPageNavigationRequest(4, 'restore', {
                page: 4,
                pageXFraction: 0.5,
                pageYFraction: 0.5,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center',
            }),
        );

        expect(createAuthority(surface).prepareOpeningPageFrame(generation)).toBe(true);
        // The page's middle at the viewport's middle: 800 / 2 - 1280 / 2.
        expect(surface.snapshot.value.openingPageFrame?.style).toEqual({
            '--scale-factor': '1.6',
            width: '960px',
            height: '1280px',
            top: '-240px',
            left: '20px',
        });
    });

    // A reader's place among pages of other shapes, in each view the viewer lays out.
    function placeShell(
        pageNumber: number,
        pages: Array<{
            widthPoints: number;
            heightPoints: number;
            rotation: number;
            userUnit: number;
        }>,
        policy: Partial<{
            viewMode: 'single' | 'facing' | 'facing-first-single';
            continuousScroll: boolean;
            viewRotation: 0 | 90 | 180 | 270;
        }>,
        anchor?: Parameters<typeof createPageNavigationRequest>[2],
    ) {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageNumber,
                pageCount: pages.length,
                width: pages[pageNumber - 1]!.widthPoints,
                height: pages[pageNumber - 1]!.heightPoints,
                pages,
            },
            pageNumber,
        );
        if (anchor) {
            surface.navigate(createPageNavigationRequest(pageNumber, 'restore', anchor));
        }
        createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: surface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'custom',
                continuousScroll: true,
                ...policy,
            }),
            readViewportSize: () => ({
                width: 1_000,
                height: 800,
            }),
        }).prepareOpeningPageFrame(generation);
        return surface.snapshot.value.openingPageFrame?.style;
    }

    it('places a page by the exact pages above it, not by its own shape repeated', () => {
        const pages = [
            {
                widthPoints: 600,
                heightPoints: 900,
                rotation: 0,
                userUnit: 1,
            },
            {
                widthPoints: 600,
                heightPoints: 300,
                rotation: 0,
                userUnit: 1,
            },
            {
                widthPoints: 600,
                heightPoints: 800,
                rotation: 0,
                userUnit: 1,
            },
        ];
        // Page 2's top at nine tenths of the viewport: 720 px down, since
        // page 1's 900 leaves room to scroll there. Pages shaped like page 2
        // would end the scroll at the document start and show it at 340.
        expect(
            placeShell(
                2,
                pages,
                {},
                {
                    page: 2,
                    pageXFraction: 0.5,
                    pageYFraction: 0,
                    viewportXFraction: 0.5,
                    viewportYFraction: 0.9,
                    affinity: 'center',
                },
            ),
        ).toMatchObject({
            width: '600px',
            height: '300px',
            top: '720px',
        });
    });

    it('places a paged facing spread from the top inset, with its page beside its partner', () => {
        const pages = Array.from({ length: 4 }, () => ({
            widthPoints: 300,
            heightPoints: 400,
            rotation: 0,
            userUnit: 1,
        }));
        const style = placeShell(4, pages, {
            viewMode: 'facing',
            continuousScroll: false,
        });
        expect(style).toMatchObject({
            width: '300px',
            height: '400px',
            top: `${String(DOCUMENT_PAGE_GUTTER_PX)}px`,
            // Spread 3-4 is centred: page 4 sits right of page 3 and the gap.
            left: `${String((1_000 - (300 * 2 + DOCUMENT_PAGE_GUTTER_PX)) / 2 + 300 + DOCUMENT_PAGE_GUTTER_PX)}px`,
        });
    });

    it('turns every page with a quarter-turned view before laying them out', () => {
        const pages = Array.from({ length: 2 }, () => ({
            widthPoints: 300,
            heightPoints: 500,
            rotation: 0,
            userUnit: 2,
        }));
        expect(placeShell(1, pages, { viewRotation: 90 })).toMatchObject({
            width: '1000px',
            height: '600px',
        });
    });

    it('sizes a continuous Fit Width shell by the widest page of the document', () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                widestPageWidth: 800,
            },
        );

        expect(createAuthority(surface).prepareOpeningPageFrame(generation)).toBe(true);
        expect(surface.snapshot.value.openingPageFrame?.style).toEqual({
            '--scale-factor': '1.2',
            width: '720px',
            height: '960px',
        });
    });

    // Pages 612x900 and 612x820: the tallest page is the widest a quarter-turned view shows.
    it.each([
        // Upright: 960 / 612 wide. Quarter-turned: 960 / 900, the tallest page.
        [0, 960, (820 * 960) / 612],
        [90, (820 * 960) / 900, (612 * 960) / 900],
    ] as const)('sizes a continuous Fit Width shell turned %i by the widest page the view shows', (viewRotation, width, height) => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageNumber: 3,
                pageCount: 3,
                width: 612,
                height: 820,
                widestPageWidth: 612,
                tallestPageHeight: 900,
            },
        );
        createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: surface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-width',
                continuousScroll: true,
                viewRotation,
            }),
            readViewportSize: () => ({
                width: 1_000,
                height: 800,
            }),
        }).prepareOpeningPageFrame(generation);

        const style = surface.snapshot.value.openingPageFrame?.style;
        expect(Number.parseFloat(style?.width ?? '')).toBe(Math.floor(width));
        expect(Number.parseFloat(style?.height ?? '')).toBe(Math.floor(height));
    });

    it('leaves cold, stale, and already-owned transactions unchanged', () => {
        const coldSurface = createDocumentOpenSurfaceSession();
        const coldGeneration = coldSurface.begin({
            documentId: pdfGeometry.documentId,
            documentRevision: 'pending',
        });
        expect(createAuthority(coldSurface).prepareOpeningPageFrame(coldGeneration)).toBe(false);
        expect(coldSurface.snapshot.value.presentation).toBe('idle');

        const ownedSurface = createDocumentOpenSurfaceSession();
        const ownedGeneration = ownedSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            pdfGeometry,
        );
        expect(createAuthority(ownedSurface).prepareOpeningPageFrame(ownedGeneration)).toBe(true);
        const ownedFrame = ownedSurface.snapshot.value.openingPageFrame;
        expect(
            createAuthority(ownedSurface, {
                width: 700,
                height: 600,
            }).prepareOpeningPageFrame(ownedGeneration),
        ).toBe(false);
        expect(ownedSurface.snapshot.value.openingPageFrame).toBe(ownedFrame);
        expect(createAuthority(ownedSurface).prepareOpeningPageFrame(ownedGeneration - 1)).toBe(false);
    });

    it('uses the page-source frame policy for DjVu documents', () => {
        const surface = createDocumentOpenSurfaceSession();
        let zoomMode: 'fit-width' | 'custom' = 'fit-width';
        const viewport = document.createElement('div');
        Object.defineProperties(viewport, {
            offsetWidth: { value: 1_018 },
            clientWidth: { value: 1_000 },
        });
        const generation = surface.begin(
            {
                documentId: '/documents/scan.djvu',
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                documentId: '/documents/scan.djvu',
                pageNumber: 7,
            },
            7,
        );
        const authority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: surface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 2,
                zoomMode,
                continuousScroll: true,
            }),
            readViewportSize: () => ({
                width: 1_000,
                height: 800,
            }),
            readViewport: () => viewport,
        });

        expect(authority.prepareOpeningPageFrame(generation)).toBe(true);
        expect(surface.snapshot.value.openingPageFrame?.style).toEqual({
            width: '960px',
            height: '1280px',
        });
        zoomMode = 'custom';
        surface.navigate(
            createPageNavigationRequest(7, 'restore', {
                page: 7,
                pageXFraction: 0.4,
                pageYFraction: 0.2375,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center',
            }),
        );
        expect(authority.prepareOpeningPageFrame(generation)).toBe(true);
        // The old 800 px viewport had the page at 20 px. The final horizontal
        // scrollbar makes it 782 px high, so restoration places it at 11 px.
        expect(authority.shell.value?.style).toMatchObject({
            width: '1200px',
            height: '1600px',
            top: '11px',
        });
    });

    it('places a restored continuous Fit Height opening frame inside the reserved classic scrollbar height even after shrinkage (S3)', () => {
        const surface = createDocumentOpenSurfaceSession();
        const viewport = document.createElement('div');
        Object.defineProperties(viewport, {
            offsetWidth: { value: 867 },
            clientWidth: { value: 850 },
        });
        const pages = Array.from({ length: 3 }, () => ({
            widthPoints: 410,
            heightPoints: 350,
            rotation: 0,
            userUnit: 1,
        }));
        const generation = surface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 3,
                pageNumber: 2,
                width: 410,
                height: 350,
                pages,
            },
            2,
        );
        surface.navigate(
            createPageNavigationRequest(2, 'restore', {
                page: 2,
                pageXFraction: 0.5,
                pageYFraction: 0.5,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center',
            }),
        );
        const authority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: surface,
            readPolicy: () => ({
                fitMode: 'height',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-height',
                continuousScroll: true,
            }),
            readViewportSize: () => ({
                width: 850,
                height: 740,
            }),
            readViewport: () => viewport,
        });

        expect(authority.prepareOpeningPageFrame(generation)).toBe(true);
        // Unobstructed 410x350 at scale 2.0 overflows 850 px (860 px), reserving the
        // 17 px bar. That shrinks the page to 683 px tall (840.1 px wide with gutters),
        // and the centered anchor must use the reserved 723 px height: 723/2 - 683/2 = 20 px.
        expect(authority.shell.value?.style).toMatchObject({
            height: '683px',
            top: '20px',
        });

        // Paged Fit Height also reserves the classic bar before sizing the opening frame.
        const pagedSurface = createDocumentOpenSurfaceSession();
        const pagedGeneration = pagedSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 1,
                pageNumber: 1,
                width: 410,
                height: 350,
                pages: [{ widthPoints: 410, heightPoints: 350, rotation: 0, userUnit: 1 }],
            },
            1,
        );
        const pagedAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-test-paged',
            openSurface: pagedSurface,
            readPolicy: () => ({
                fitMode: 'height',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-height',
                continuousScroll: false,
            }),
            readViewportSize: () => ({ width: 850, height: 740 }),
            readViewport: () => viewport,
        });
        expect(pagedAuthority.prepareOpeningPageFrame(pagedGeneration)).toBe(true);
        expect(pagedAuthority.shell.value?.style).toMatchObject({
            height: '683px',
            top: '20px',
        });

        // Single-page continuous restore clamps to the arrived 723 px track height, not 740 px.
        const singleSurface = createDocumentOpenSurfaceSession();
        const singleGeneration = singleSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 1,
                pageNumber: 1,
                width: 410,
                height: 350,
                pages: [{ widthPoints: 410, heightPoints: 350, rotation: 0, userUnit: 1 }],
            },
            1,
        );
        singleSurface.navigate(
            createPageNavigationRequest(1, 'restore', {
                page: 1,
                pageXFraction: 0.5,
                pageYFraction: 0.6,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center',
            }),
        );
        const singleAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-test-single',
            openSurface: singleSurface,
            readPolicy: () => ({
                fitMode: 'height',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-height',
                continuousScroll: true,
            }),
            readViewportSize: () => ({ width: 850, height: 740 }),
            readViewport: () => viewport,
        });
        expect(singleAuthority.prepareOpeningPageFrame(singleGeneration)).toBe(true);
        expect(singleAuthority.shell.value?.style).toMatchObject({
            height: '683px',
            top: '20px',
        });

        // Fallback path (without geometry.pages) also reserves the classic bar when shown overflows.
        const fallbackSurface = createDocumentOpenSurfaceSession();
        const fallbackGeneration = fallbackSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 1,
                pageNumber: 1,
                width: 410,
                height: 350,
            },
            1,
        );
        const fallbackAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-test-fallback',
            openSurface: fallbackSurface,
            readPolicy: () => ({
                fitMode: 'height',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-height',
                continuousScroll: true,
            }),
            readViewportSize: () => ({ width: 850, height: 740 }),
            readViewport: () => viewport,
        });
        expect(fallbackAuthority.prepareOpeningPageFrame(fallbackGeneration)).toBe(true);
        expect(fallbackAuthority.shell.value?.style).toMatchObject({
            height: '683px',
        });
        expect(fallbackSurface.snapshot.value.openingPageFrame?.targetRowHeight).toBe(683);
    });

    it('equalizes both complete-table and fallback opening frames and avoids double-scaling wheel zoom', () => {
        const tableSurface = createDocumentOpenSurfaceSession();
        const tableGeneration = tableSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 4,
                pageNumber: 1,
                width: 300,
                height: 400,
                widestPageWidth: 1_280,
                tallestPageHeight: 906,
                pages: [
                    { widthPoints: 300, heightPoints: 400, rotation: 0, userUnit: 1 },
                    { widthPoints: 600, heightPoints: 800, rotation: 0, userUnit: 1 },
                    { widthPoints: 600, heightPoints: 800, rotation: 0, userUnit: 1 },
                    { widthPoints: 1_280, heightPoints: 906, rotation: 0, userUnit: 1 },
                ],
            },
            1,
        );
        const tableAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-equalize-table',
            openSurface: tableSurface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-width',
                continuousScroll: true,
                equalizePageWidths: true,
            }),
            readViewportSize: () => ({ width: 1_000, height: 800 }),
        });
        expect(tableAuthority.prepareOpeningPageFrame(tableGeneration)).toBe(true);
        // Median width of [300, 600, 600, 1280] is 600pt (oversized 1280pt scan shrinks instead of hijacking scale).
        // Continuous Fit Width on 1000px viewport fits 600pt into 960px -> box scale 1.6.
        // Equalized page 1 is 600x800 -> 960x1280px at box scale 1.6.
        expect(tableSurface.snapshot.value.openingPageFrame?.scale).toBeCloseTo(960 / 600, 6);
        expect(Number.parseFloat(tableAuthority.shell.value?.style.width ?? '')).toBeCloseTo(960, 6);
        expect(Number.parseFloat(tableAuthority.shell.value?.style.height ?? '')).toBeCloseTo(1280, 6);

        // Fallback branch without pages table equalizes against the opening page's own width rather than an outlier max.
        const fallbackSurface = createDocumentOpenSurfaceSession();
        const fallbackGeneration = fallbackSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 2,
                pageNumber: 1,
                width: 600,
                height: 800,
                widestPageWidth: 1_280,
                tallestPageHeight: 906,
            },
            1,
        );
        const fallbackAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-equalize-fallback',
            openSurface: fallbackSurface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-width',
                continuousScroll: true,
                equalizePageWidths: true,
            }),
            readViewportSize: () => ({ width: 1_000, height: 800 }),
        });
        expect(fallbackAuthority.prepareOpeningPageFrame(fallbackGeneration)).toBe(true);
        expect(fallbackSurface.snapshot.value.openingPageFrame?.scale).toBeCloseTo(960 / 600, 6);
        expect(Number.parseFloat(fallbackAuthority.shell.value?.style.width ?? '')).toBeCloseTo(960, 6);
        expect(Number.parseFloat(fallbackAuthority.shell.value?.style.height ?? '')).toBeCloseTo(1280, 6);

        // Continuous Fit Height with equalized widths still fits every row to available height
        // (preserving per-row targetRowHeight) instead of shrinking landscape/shorter pages to a document median.
        const fitHeightSurface = createDocumentOpenSurfaceSession();
        const fitHeightGeneration = fitHeightSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 3,
                pageNumber: 3,
                width: 1_280,
                height: 906,
                pages: [
                    { widthPoints: 600, heightPoints: 800, rotation: 0, userUnit: 1 },
                    { widthPoints: 600, heightPoints: 800, rotation: 0, userUnit: 1 },
                    { widthPoints: 1_280, heightPoints: 906, rotation: 0, userUnit: 1 },
                ],
            },
            3,
        );
        const fitHeightAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-equalize-fit-height',
            openSurface: fitHeightSurface,
            readPolicy: () => ({
                fitMode: 'height',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-height',
                continuousScroll: true,
                equalizePageWidths: true,
            }),
            readViewportSize: () => ({ width: 1_000, height: 840 }),
        });
        expect(fitHeightAuthority.prepareOpeningPageFrame(fitHeightGeneration)).toBe(true);
        // Available height is 800px; equalized page 3 is 600x424.6875 -> box scale 800/424.6875 -> renders at full 800px height.
        const expectedEqualizedPage3Scale = 800 / ((906 * 600) / 1_280);
        expect(fitHeightSurface.snapshot.value.openingPageFrame?.targetRowHeight).toBe(800);
        expect(fitHeightSurface.snapshot.value.openingPageFrame?.scale).toBeCloseTo(expectedEqualizedPage3Scale, 6);
        expect(Number.parseFloat(fitHeightAuthority.shell.value?.style.width ?? '')).toBeCloseTo(1130, 6);
        expect(fitHeightAuthority.shell.value?.style.height).toBe('800px');
        expect(Number(fitHeightAuthority.shell.value?.style['--scale-factor'])).toBeCloseTo(800 / 906, 6);

        // Opening wheel zoom starts from box scale 1 (not render scale 2) on a 300pt page equalized to 600px.
        const wheelSurface = createDocumentOpenSurfaceSession();
        const wheelGeneration = wheelSurface.begin(
            {
                documentId: pdfGeometry.documentId,
                documentRevision: 'pending',
            },
            {
                ...pdfGeometry,
                pageCount: 2,
                pageNumber: 1,
                width: 300,
                height: 400,
                widestPageWidth: 600,
                tallestPageHeight: 800,
            },
            1,
        );
        wheelSurface.commitOpeningPageFrame(wheelGeneration, {
            generation: wheelGeneration,
            ownerId: 'compat-fit-scale',
            pageNumber: 1,
            intentKey: 'fit-width:1',
            scale: 1,
            style: { width: '600px', height: '800px' },
        });
        const writtenZoomStates: unknown[] = [];
        const wheelAuthority = createDocumentOpeningPageFrame({
            instanceId: 'chassis-equalize-wheel',
            openSurface: wheelSurface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 1,
                zoomMode: 'fit-width',
                continuousScroll: true,
                equalizePageWidths: true,
            }),
            readViewportSize: () => ({ width: 1_000, height: 800 }),
            readZoom: () => ({
                state: { kind: 'fit', axis: 'width' },
                manualScale: 1,
                set: (state) => writtenZoomStates.push(state),
            }),
        });
        const shellEl = document.createElement('div');
        shellEl.id = wheelAuthority.shell.value!.id;
        shellEl.getBoundingClientRect = () => new DOMRect(0, 0, 600, 800);
        document.body.append(shellEl);
        try {
            wheelAuthority.zoomOpeningShell({
                intent: 'zoom',
                deltaPx: -100,
                event: {
                    cancelable: true,
                    clientX: 300,
                    clientY: 400,
                    defaultPrevented: false,
                    deltaMode: 0,
                    deltaX: 0,
                    deltaY: -100,
                    timeStamp: 1,
                    preventDefault() {},
                },
            });
            expect(writtenZoomStates).toHaveLength(1);
            const zoomState = writtenZoomStates[0] as { kind: string; scale: number };
            expect(zoomState.kind).toBe('custom');
            // Starting from prepared frame scale 1 (not fallback 600/300 = 2), deltaPx -100 lands near exp(0.16) (~1.17).
            expect(zoomState.scale).toBeCloseTo(Math.exp(0.16), 2);
        } finally {
            shellEl.remove();
        }
    });

    it('snaps PDF opening frame and trailing spacer to the pixel-grid step on fractional DPR screens', () => {
        // A4 (595.28 x 841.89) at 200% zoom with DPR 1.25 (step = 4):
        // unsnapped 1190.56 x 1683.78 must snap to 1188 x 1680 so handoff never shrinks the page wrapper.
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: '/tmp/a4-fractional.pdf',
                documentRevision: 'rev-1',
            },
            {
                ...pdfGeometry,
                documentId: '/tmp/a4-fractional.pdf',
                pageNumber: 1,
                pageCount: 2,
                width: 595.28,
                height: 841.89,
                pages: [
                    { widthPoints: 595.28, heightPoints: 841.89, rotation: 0, userUnit: 1 },
                    { widthPoints: 595.28, heightPoints: 841.89, rotation: 0, userUnit: 1 },
                ],
            },
        );
        createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: surface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 2,
                zoomMode: 'custom',
                continuousScroll: true,
            }),
            readViewportSize: () => ({ width: 1_500, height: 1_100 }),
            readDimensionRoundStep: () => 4,
        }).prepareOpeningPageFrame(generation);

        const frame = surface.snapshot.value.openingPageFrame;
        expect(frame?.style.width).toBe('1188px');
        expect(frame?.style.height).toBe('1680px');
        expect(frame?.trailingSpacerHeight).toBe(1680);

        // Fallback branch without full page table snaps identically.
        const fallbackSurface = createDocumentOpenSurfaceSession();
        const fallbackGen = fallbackSurface.begin(
            {
                documentId: '/tmp/a4-fractional-fallback.pdf',
                documentRevision: 'rev-1',
            },
            {
                ...pdfGeometry,
                documentId: '/tmp/a4-fractional-fallback.pdf',
                pageNumber: 1,
                pageCount: 1,
                width: 595.28,
                height: 841.89,
            },
        );
        createDocumentOpeningPageFrame({
            instanceId: 'chassis-test',
            openSurface: fallbackSurface,
            readPolicy: () => ({
                fitMode: 'width',
                viewMode: 'single',
                zoom: 2,
                zoomMode: 'custom',
                continuousScroll: true,
            }),
            readViewportSize: () => ({ width: 1_500, height: 1_100 }),
            readDimensionRoundStep: () => 4,
        }).prepareOpeningPageFrame(fallbackGen);

        expect(fallbackSurface.snapshot.value.openingPageFrame?.style).toMatchObject({
            width: '1188px',
            height: '1680px',
        });
    });
});
