import {describe, expect, it} from 'vitest';
import {computed, effectScope, nextTick, ref} from 'vue';
import type {Ref} from 'vue';
import {DEFAULT_ANNOTATION_SETTINGS} from '@app/constants/annotationDefaults';
import {createDocumentOpenSurfaceSession} from '@app/modules/document-viewer/public';
import {useWorkspaceViewerShellState} from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';
import {requirePageNumber} from '@contracts/pageNumbers';
import {useWorkspaceViewerDefaults} from '@app/modules/workspace-shell/composables/useWorkspaceViewerDefaults';
import type {TPdfSource} from '@app/types/pdfUi';
import type {ISettingsData, TPdfViewRotation} from '@contracts/shared';
import {DEFAULT_SETTINGS, sanitizeSettings} from '@contracts/settings';

function createDefaultsSetup(
    settings: Partial<ISettingsData> = {},
    options: {
        initialDocumentSourceKey?: unknown;
        preserveInitialStateForFirstSource?: boolean;
    } = {},
) {
    const scope = effectScope();
    const appSettings = ref<ISettingsData>(
        sanitizeSettings({
            ...DEFAULT_SETTINGS,
            ...settings,
        }),
    );
    const annotationSettings = ref({
        ...DEFAULT_ANNOTATION_SETTINGS,
        highlightColor: '#111111',
        underlineColor: '#222222',
        strikethroughColor: '#333333',
        squigglyColor: '#444444',
        inkColor: '#555555',
        shapeColor: '#666666',
    });
    const viewMode = ref<ISettingsData['defaultViewMode']>('facing');
    const viewRotation = ref<TPdfViewRotation>(0);
    const continuousScroll = ref(false);
    const owner = scope.run(() =>
        useWorkspaceViewerShellState(
            {
                surfaceMode: 'reader',
                currentPage: 1,
                zoom: 2,
                zoomMode: 'custom',
                fitMode: 'height',
                viewMode: 'single',
                showSidebar: false,
                sidebarTab: 'thumbnails',
                sidebarWidth: 272,
                continuousScroll: true,
            },
            createDocumentOpenSurfaceSession(),
        ),
    )!;
    const {fitMode, zoom, zoomMode, zoomState, setZoomState} = owner;
    const runtimeZoom = ref(2);
    const effectiveZoom = computed(() => runtimeZoom.value);
    const pdfSrc = ref<TPdfSource | null>(null);
    const documentSourceKey = ref<unknown>(options.initialDocumentSourceKey ?? null);

    const defaults = scope.run(() =>
        useWorkspaceViewerDefaults({
            appSettings,
            annotationSettings,
            viewMode,
            viewRotation,
            continuousScroll,
            zoomState,
            setZoomState,
            zoom,
            effectiveZoom,
            pdfSrc,
            documentSourceKey,
            preserveInitialStateForFirstSource: options.preserveInitialStateForFirstSource,
        }),
    );

    if (!defaults) {
        throw new Error('Failed to create workspace viewer defaults');
    }

    return {
        appSettings,
        annotationSettings,
        viewMode,
        viewRotation,
        continuousScroll,
        fitMode,
        zoomState,
        setZoomState,
        zoom,
        effectiveZoom,
        runtimeZoom,
        zoomMode,
        pdfSrc,
        documentSourceKey,
        defaults,
        stop: () => scope.stop(),
    };
}

async function openPdf(pdfSrc: Ref<TPdfSource | null>) {
    pdfSrc.value = new Blob([], {type: 'application/pdf'});
    await nextTick();
}

describe('useWorkspaceViewerDefaults', () => {
    it('prepares the configured view before a synchronous open starts from an empty workspace', () => {
        const setup = createDefaultsSetup({
            defaultZoomPreset: 'fit-width',
            defaultViewMode: 'single',
            defaultContinuousScroll: true,
        });

        try {
            expect(setup.documentSourceKey.value).toBeNull();
            expect(setup.fitMode.value).toBe('width');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('fit-width');
            expect(setup.viewMode.value).toBe('single');
            expect(setup.continuousScroll.value).toBe(true);
        } finally {
            setup.stop();
        }
    });

    it('prepares a numeric zoom preset before a synchronous open starts', () => {
        const setup = createDefaultsSetup({defaultZoomPreset: '150'});

        try {
            expect(setup.documentSourceKey.value).toBeNull();
            expect(setup.zoom.value).toBe(1.5);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');
        } finally {
            setup.stop();
        }
    });

    it('keeps a view seeded for its admitted source when that source is shown, and defaults any other', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'}, {initialDocumentSourceKey: '/tmp/previous-working.pdf'});
        const seed = (source: string) =>
            setup.defaults.seedViewForSource(
                {
                    zoom: 1.85,
                    zoomMode: 'custom',
                    viewMode: 'single',
                    continuousScroll: true,
                    viewRotation: 90,
                },
                source,
            );

        try {
            // A replacing open: seeded, the old source reset, the admitted one shown.
            seed('/tmp/remembered-working.pdf');
            setup.documentSourceKey.value = null;
            await nextTick();
            setup.documentSourceKey.value = '/tmp/remembered-working.pdf';
            await nextTick();
            expect([
                setup.zoomMode.value,
                setup.zoom.value,
                setup.viewMode.value,
                setup.continuousScroll.value,
                setup.viewRotation.value,
            ]).toEqual(['custom', 1.85, 'single', true, 90]);

            // An open seeded for one source that shows another takes that one's defaults.
            seed('/tmp/seeded-working.pdf');
            setup.documentSourceKey.value = '/tmp/unrelated-working.pdf';
            await nextTick();
            expect(setup.zoomMode.value).toBe('fit-width');
        } finally {
            setup.stop();
        }
    });

    it('applies an admitted reading view to its current source before pages are exposed', () => {
        const source = '/docs/admitted.pdf';
        const setup = createDefaultsSetup({}, {initialDocumentSourceKey: source});
        try {
            setup.defaults.seedViewForSource(
                {
                    zoom: 1.4,
                    zoomMode: 'fit-width',
                    viewMode: 'single',
                    continuousScroll: true,
                    viewRotation: 90,
                },
                source,
            );
            expect(setup.zoomMode.value).toBe('fit-width');
            expect(setup.fitMode.value).toBe('width');
            expect(setup.viewRotation.value).toBe(90);
            expect(setup.continuousScroll.value).toBe(true);
            expect(setup.viewMode.value).toBe('single');
        } finally {
            setup.stop();
        }
    });

    it("shows a seed at once when nothing is shown, and keeps the reader's later zoom when the source arrives", async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'});

        try {
            // A normal open's reading view, before its source exists.
            setup.defaults.seedViewForSource(
                {
                    zoom: 1.85,
                    zoomMode: 'custom',
                    viewMode: 'single',
                    continuousScroll: true,
                    viewRotation: 0,
                },
                null,
            );
            expect([setup.zoomMode.value, setup.zoom.value]).toEqual(['custom', 1.85]);

            // The reader zooms the opening view, then the source is shown.
            setup.defaults.handleZoomIn();
            const readerZoom = setup.zoom.value;
            setup.documentSourceKey.value = '/tmp/remembered-working.pdf';
            await nextTick();

            expect(readerZoom).toBeGreaterThan(1.85);
            expect([setup.zoomMode.value, setup.zoom.value]).toEqual(['custom', readerZoom]);
        } finally {
            setup.stop();
        }
    });

    it('defaults a source reopened after the open that seeded it ended without showing it', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'});

        try {
            const view = {
                zoom: 1.85,
                zoomMode: 'custom' as const,
                viewMode: 'single' as const,
                continuousScroll: true,
                viewRotation: 0 as const,
            };
            // An older open ending does not withdraw a newer open's seed.
            const withdrawOlder = setup.defaults.seedViewForSource(view, '/docs/older.djvu');
            const withdrawNewer = setup.defaults.seedViewForSource(view, '/docs/book.djvu');
            withdrawOlder();
            setup.documentSourceKey.value = '/docs/book.djvu';
            await nextTick();
            expect(setup.zoom.value).toBe(1.85);

            // The open failed or was cancelled: the same source reopened
            // later, unseeded, takes its defaults.
            withdrawNewer();
            setup.documentSourceKey.value = null;
            await nextTick();
            setup.defaults.seedViewForSource(view, '/docs/book.djvu')();
            setup.documentSourceKey.value = '/docs/book.djvu';
            await nextTick();
            expect(setup.zoomMode.value).toBe('fit-width');
        } finally {
            setup.stop();
        }
    });

    it("leaves the shown document's view as it is while a seed for the next source waits, and after it is withdrawn", async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'}, {initialDocumentSourceKey: '/tmp/shown-working.pdf'});

        try {
            const shown = [setup.zoomMode.value, setup.zoom.value, setup.viewMode.value];
            const withdraw = setup.defaults.seedViewForSource(
                {
                    zoom: 1.85,
                    zoomMode: 'custom',
                    viewMode: 'single',
                    continuousScroll: true,
                    viewRotation: 0,
                },
                '/tmp/failed-working.pdf',
            );
            expect([setup.zoomMode.value, setup.zoom.value, setup.viewMode.value]).toEqual(shown);

            // The open failed before its source was shown.
            withdraw();
            await nextTick();
            expect([setup.zoomMode.value, setup.zoom.value, setup.viewMode.value]).toEqual(shown);
        } finally {
            setup.stop();
        }
    });

    const letter = {width: 612, height: 792};
    const foldOut = {width: 1224, height: 792};
    it.each([
        {preset: 'fit-width', viewMode: 'single', pages: [letter, letter], viewport: {width: 1600, height: 860}, fit: 'fit-height'},
        {preset: 'fit-height', viewMode: 'single', pages: [letter, letter], viewport: {width: 1000, height: 800}, fit: 'fit-height'},
        {
            preset: 'fit-height',
            viewMode: 'single',
            pages: [{width: 1900, height: 800}],
            viewport: {width: 1600, height: 860},
            fit: 'fit-width',
        },
        // Two facing leaves at fit-height would be 1170 px wide in a 1000 px viewport.
        {preset: 'fit-height', viewMode: 'facing', pages: [letter, letter], viewport: {width: 1000, height: 800}, fit: 'fit-width'},
        {preset: 'fit-height', viewMode: 'facing', pages: [letter], viewport: {width: 1000, height: 800}, fit: 'fit-height'},
        // A mixed-size spread is as wide as its own pages: twice the first
        // page's width would fit the height here, and the other way below.
        {preset: 'fit-height', viewMode: 'facing', pages: [letter, foldOut], viewport: {width: 1400, height: 800}, fit: 'fit-width'},
        {preset: 'fit-width', viewMode: 'facing', pages: [foldOut, letter], viewport: {width: 2000, height: 800}, fit: 'fit-height'},
        // A row with a page not yet measured has no fit to choose.
        {preset: 'fit-height', viewMode: 'facing', pages: [letter, null], viewport: {width: 1000, height: 800}, fit: null},
        // Without an opening (no preflight shape, as in Browser) the height fits.
        {preset: 'fit-width', viewMode: 'facing', pages: null, viewport: {width: 1000, height: 800}, fit: 'fit-height'},
        {preset: 'fit-width', viewMode: 'single', pages: [letter], viewport: null, fit: 'fit-height'},
        {preset: '100', viewMode: 'single', pages: [letter], viewport: {width: 1600, height: 860}, fit: null},
    ] as const)(
        'fits the whole opening $viewMode row of $pages in $viewport.width x $viewport.height under the $preset default as $fit',
        ({preset, viewMode, pages, viewport, fit}) => {
            const setup = createDefaultsSetup({defaultZoomPreset: preset, defaultViewMode: viewMode});
            const opening = pages && {
                pageNumber: requirePageNumber(1),
                pageCount: pages.length,
                pageSize: (pageNumber: number) => pages[pageNumber - 1] ?? null,
            };
            try {
                expect(setup.defaults.resolveWholePageFit(opening, viewport)).toBe(fit);
            } finally {
                setup.stop();
            }
        },
    );

    it('zooms from the renderer scale after requesting a fit mode', () => {
        const setup = createDefaultsSetup({defaultZoomPreset: '150'});

        try {
            setup.defaults.handleZoomIn();
            setup.defaults.applyView({
                zoom: null,
                zoomMode: 'fit-width',
                viewMode: null,
                continuousScroll: null,
                viewRotation: null,
            });
            setup.defaults.handleZoomIn();
            expect(setup.zoom.value).toBeCloseTo(setup.runtimeZoom.value + 0.25);
        } finally {
            setup.stop();
        }
    });

    it('keeps the scale now shown for a saved custom mode that has no scale of its own', () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'});

        try {
            setup.runtimeZoom.value = 1.37;
            setup.defaults.applyView({
                zoom: null,
                zoomMode: 'custom',
                viewMode: null,
                continuousScroll: null,
                viewRotation: null,
            });
            expect([setup.zoomMode.value, setup.zoom.value]).toEqual(['custom', 1.37]);
        } finally {
            setup.stop();
        }
    });

    it('preserves a document source already attached during setup', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'}, {initialDocumentSourceKey: 'pdf:/docs/transferred.pdf'});

        try {
            expect(setup.fitMode.value).toBe('height');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');

            setup.documentSourceKey.value = 'pdf:/docs/replacement.pdf';
            await nextTick();

            expect(setup.fitMode.value).toBe('width');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('fit-width');
        } finally {
            setup.stop();
        }
    });

    it('applies fit-width as the sanitized default zoom preset', async () => {
        const setup = createDefaultsSetup({
            defaultZoomPreset: 'fit-width',
            defaultAnnotationColor: '#123456',
            defaultViewMode: 'single',
            defaultContinuousScroll: true,
        });

        try {
            await openPdf(setup.pdfSrc);

            expect(setup.fitMode.value).toBe('width');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('fit-width');
            expect(setup.viewMode.value).toBe('single');
            expect(setup.continuousScroll.value).toBe(true);
            expect(setup.annotationSettings.value).toMatchObject({
                highlightColor: '#123456',
                underlineColor: '#123456',
                strikethroughColor: '#123456',
                squigglyColor: '#123456',
                inkColor: '#123456',
                shapeColor: '#123456',
            });
        } finally {
            setup.stop();
        }
    });

    it('applies fit-height as the default zoom preset', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-height'});

        try {
            await openPdf(setup.pdfSrc);

            expect(setup.fitMode.value).toBe('height');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('fit-height');
        } finally {
            setup.stop();
        }
    });

    it.each([
        ['100', 1],
        ['125', 1.25],
        ['150', 1.5],
    ] as const)('applies numeric default zoom preset %s as custom zoom', async (preset, expectedZoom) => {
        const setup = createDefaultsSetup({defaultZoomPreset: preset});

        try {
            await openPdf(setup.pdfSrc);

            expect(setup.zoom.value).toBe(expectedZoom);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');
        } finally {
            setup.stop();
        }
    });

    it('applies fit-width when settings sanitization rejects the stored preset', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'unsupported' as ISettingsData['defaultZoomPreset']});

        try {
            await openPdf(setup.pdfSrc);

            expect(setup.appSettings.value.defaultZoomPreset).toBe(DEFAULT_SETTINGS.defaultZoomPreset);
            expect(setup.fitMode.value).toBe('width');
            expect(setup.zoomMode.value).toBe('fit-width');
        } finally {
            setup.stop();
        }
    });

    it('applies viewer defaults when a non-PDF document source opens', async () => {
        const setup = createDefaultsSetup({
            defaultZoomPreset: '125',
            defaultViewMode: 'facing',
            defaultContinuousScroll: true,
        });

        try {
            setup.documentSourceKey.value = 'djvu:/docs/scan.djvu';
            await nextTick();

            expect(setup.viewMode.value).toBe('facing');
            expect(setup.continuousScroll.value).toBe(true);
            expect(setup.zoom.value).toBe(1.25);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');
        } finally {
            setup.stop();
        }
    });

    it('restores configured defaults when a document source closes', async () => {
        const setup = createDefaultsSetup({
            defaultZoomPreset: '125',
            defaultViewMode: 'single',
            defaultContinuousScroll: true,
        });

        try {
            await openPdf(setup.pdfSrc);
            setup.setZoomState({kind: 'custom', scale: 1.44});
            setup.runtimeZoom.value = 1.44;
            setup.setZoomState({kind: 'fit', axis: 'height'});
            setup.viewMode.value = 'facing';
            setup.continuousScroll.value = false;
            setup.viewRotation.value = 90;

            setup.pdfSrc.value = null;
            await nextTick();

            expect(setup.zoom.value).toBe(1.25);
            expect(setup.effectiveZoom.value).toBe(1.44);
            expect(setup.zoomMode.value).toBe('custom');
            expect(setup.viewMode.value).toBe('single');
            expect(setup.continuousScroll.value).toBe(true);
            expect(setup.viewRotation.value).toBe(0);
        } finally {
            setup.stop();
        }
    });

    it('restores defaults when one document identity replaces another without an empty state', async () => {
        const setup = createDefaultsSetup({
            defaultZoomPreset: '125',
            defaultViewMode: 'single',
            defaultContinuousScroll: true,
        });

        try {
            setup.documentSourceKey.value = 'pdf:/docs/a.pdf';
            await nextTick();
            setup.setZoomState({kind: 'custom', scale: 5.33});
            setup.runtimeZoom.value = 5.33;
            setup.viewMode.value = 'facing';
            setup.continuousScroll.value = false;
            setup.viewRotation.value = 90;

            setup.documentSourceKey.value = 'djvu:/docs/b.djvu';
            await nextTick();

            expect(setup.zoom.value).toBe(1.25);
            expect(setup.effectiveZoom.value).toBe(5.33);
            expect(setup.zoomMode.value).toBe('custom');
            expect(setup.viewMode.value).toBe('single');
            expect(setup.continuousScroll.value).toBe(true);
            expect(setup.viewRotation.value).toBe(0);
        } finally {
            setup.stop();
        }
    });

    it('preserves viewer state across a source refresh for the same document identity', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: '125'});

        try {
            setup.documentSourceKey.value = 'pdf:/docs/a.pdf';
            await nextTick();
            setup.setZoomState({kind: 'custom', scale: 1.44});
            setup.runtimeZoom.value = 1.44;
            setup.pdfSrc.value = new Blob(['refreshed'], {type: 'application/pdf'});
            await nextTick();

            expect(setup.zoom.value).toBe(1.44);
            expect(setup.effectiveZoom.value).toBe(1.44);
        } finally {
            setup.stop();
        }
    });

    it('preserves restored viewer state when the first source is reacquired', async () => {
        const setup = createDefaultsSetup({defaultZoomPreset: 'fit-width'}, {preserveInitialStateForFirstSource: true});

        try {
            expect(setup.viewMode.value).toBe('facing');
            expect(setup.continuousScroll.value).toBe(false);
            expect(setup.fitMode.value).toBe('height');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');

            setup.documentSourceKey.value = 'djvu:/docs/restored.djvu';
            await nextTick();

            expect(setup.viewMode.value).toBe('facing');
            expect(setup.continuousScroll.value).toBe(false);
            expect(setup.fitMode.value).toBe('height');
            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('custom');

            setup.documentSourceKey.value = 'pdf:/docs/replacement.pdf';
            await nextTick();

            expect(setup.zoom.value).toBe(2);
            expect(setup.effectiveZoom.value).toBe(2);
            expect(setup.zoomMode.value).toBe('fit-width');
        } finally {
            setup.stop();
        }
    });
});
