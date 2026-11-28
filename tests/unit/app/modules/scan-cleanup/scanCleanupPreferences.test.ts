import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {reactive} from 'vue';
import type {IScanCleanupPageOverride} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {DEFAULT_SCAN_CLEANUP_PREFERENCES, toPlainScanCleanupOptions} from '@contracts/scan-cleanup/scanCleanupSettings';
import {
    adoptScanCleanupDocumentKey,
    copyScanCleanupDocumentPreferences,
    DEFAULT_SCAN_CLEANUP_DOCUMENT_OUTPUT_MODE,
    loadScanCleanupDocumentMargins,
    loadScanCleanupDocumentOutputMode,
    loadScanCleanupDocumentOverrides,
    loadScanCleanupDocumentPageOverrideDefaults,
    loadScanCleanupPreferences,
    resetScanCleanupDocumentOverrides,
    saveScanCleanupDocumentPreferences,
    saveScanCleanupDocumentOverrides,
    saveScanCleanupDocumentMargins,
    saveScanCleanupDocumentOutputMode,
    saveScanCleanupPreferences,
    type IScanCleanupPreferenceStorage,
} from '@app/utils/browserScanCleanupPreferences';

function memoryStorage(): IScanCleanupPreferenceStorage {
    const values = new Map<string, string>();
    return {
        get: (key) => values.get(key) ?? null,
        set: (key, value) => {
            values.set(key, value);
        },
    };
}

describe('scan cleanup preferences', () => {
    afterEach(() => vi.unstubAllGlobals());
    it('copies the first available whole document entry for Save As, keeps both entries recent and existing settings intact, and reports refused storage', async () => {
        const storage = memoryStorage();
        const storageKey = 'evb.scanCleanup.documentOverrides.v1';
        const now = 1_800_000_000_000;
        const clock = vi.spyOn(Date, 'now').mockReturnValue(now);
        onTestFinished(() => clock.mockRestore());
        const source = {
            updatedAt: 1,
            outputMode: 'grayscale',
            overrides: {'1': createScanCleanupPageOverride({outputModeOverride: 'color'})},
            pageOverrideDefaults: createScanCleanupPageOverride({rotationDegrees: 90}),
            marginsMm: {
                leftMm: 1,
                topMm: 2,
                rightMm: 3,
                bottomMm: 4,
            },
            rasterDimensionsByPage: {
                '1': {
                    width: 1800,
                    height: 1200,
                },
            },
            documentRevision: 'source-revision',
        };
        const working = {
            updatedAt: 2,
            outputMode: 'bw',
            overrides: {'2': createScanCleanupPageOverride({rotationDegrees: 180})},
        };
        const existing = {
            updatedAt: 3,
            outputMode: 'color',
        };
        storage.set(
            storageKey,
            JSON.stringify({
                source,
                working,
                existing,
                reset: {},
            }),
        );
        const entries = () => JSON.parse(storage.get(storageKey) ?? '{}');

        await copyScanCleanupDocumentPreferences(['source', 'working'], 'saved', storage);
        // The source stays as it was apart from its time, which the size bound reads.
        expect(entries()).toEqual({
            source: {
                ...source,
                updatedAt: now,
            },
            working,
            existing,
            reset: {},
            saved: {
                ...source,
                updatedAt: now,
            },
        });

        await copyScanCleanupDocumentPreferences(['missing', 'working'], 'legacy-saved', storage);
        expect(entries()['legacy-saved']).toEqual({
            ...working,
            updatedAt: now,
        });
        // An intentionally reset first entry still wins over the fallback.
        await copyScanCleanupDocumentPreferences(['reset', 'working'], 'reset-saved', storage);
        expect(entries()['reset-saved']).toEqual({updatedAt: now});

        const before = storage.get(storageKey);
        await copyScanCleanupDocumentPreferences(['source', 'working'], 'existing', storage);
        await copyScanCleanupDocumentPreferences(['missing'], 'absent-saved', storage);
        expect(storage.get(storageKey)).toBe(before);
        await expect(
            copyScanCleanupDocumentPreferences(['source'], 'refused-saved', {
                get: storage.get,
                set: () => false,
            }),
        ).rejects.toThrow('Failed to persist scan-cleanup document preferences');
        expect(storage.get(storageKey)).toBe(before);
        expect(entries().source).toEqual({
            ...source,
            updatedAt: now,
        });
        expect(entries().working).toEqual({
            ...working,
            updatedAt: now,
        });
        expect(entries().existing).toEqual(existing);
    });

    it('moves a document saved under its reference to its source hash once the hash is known', async () => {
        const storage = memoryStorage();
        const sourceSha256 = 'a'.repeat(64);
        await saveScanCleanupDocumentOutputMode('/docs/book.pdf', 'grayscale', storage);

        expect(await adoptScanCleanupDocumentKey(null, '/docs/book.pdf', storage)).toBe('/docs/book.pdf');
        expect(await adoptScanCleanupDocumentKey(sourceSha256.toUpperCase(), '/docs/book.pdf', storage)).toBe(sourceSha256);
        expect(loadScanCleanupDocumentOutputMode(sourceSha256, storage)).toBe('grayscale');
        expect(loadScanCleanupDocumentOutputMode('/docs/book.pdf', storage)).toBe('auto');
        // Reopened under another reference, the document keeps its preferences.
        expect(await adoptScanCleanupDocumentKey(sourceSha256, '/docs/book-copy.pdf', storage)).toBe(sourceSha256);
        expect(loadScanCleanupDocumentOutputMode(sourceSha256, storage)).toBe('grayscale');
    });

    it('reports a document edit that storage refuses', async () => {
        const storage: IScanCleanupPreferenceStorage = {
            get: () => null,
            set: () => false,
        };
        await expect(saveScanCleanupDocumentOutputMode('/docs/book.pdf', 'bw', storage)).rejects.toThrow('Failed to persist');
        await expect(saveScanCleanupDocumentPreferences('/docs/book.pdf', {outputMode: 'bw'}, storage)).rejects.toThrow(
            'Failed to persist',
        );
    });

    it('reads the legacy document settings when storage refuses their adoption', async () => {
        const storage = memoryStorage();
        const legacyKey = '/docs/book.pdf';
        const sourceSha256 = 'a'.repeat(64);
        await saveScanCleanupDocumentOutputMode(legacyKey, 'grayscale', storage);
        await saveScanCleanupDocumentOverrides(legacyKey, {'2': createScanCleanupPageOverride({rotationDegrees: 90})}, storage);
        const refusedStorage: IScanCleanupPreferenceStorage = {
            get: storage.get,
            set: () => false,
        };

        const key = await adoptScanCleanupDocumentKey(sourceSha256, legacyKey, refusedStorage);

        expect(key).toBe(legacyKey);
        expect(loadScanCleanupDocumentOutputMode(key, refusedStorage)).toBe('grayscale');
        expect(loadScanCleanupDocumentOverrides(key, refusedStorage)['2']?.rotationDegrees).toBe(90);
        expect(loadScanCleanupDocumentOverrides(sourceSha256, refusedStorage)).toEqual({});
        expect(await adoptScanCleanupDocumentKey(sourceSha256, legacyKey, storage)).toBe(sourceSha256);
        expect(loadScanCleanupDocumentOutputMode(sourceSha256, storage)).toBe('grayscale');
    });

    it('defaults the document output mode to automatic recommendation', () => {
        expect(DEFAULT_SCAN_CLEANUP_DOCUMENT_OUTPUT_MODE).toBe('auto');
    });

    it('saves and restores global settings without persisting document output mode', async () => {
        const storage = memoryStorage();
        const preferencesWithLegacyField = {
            ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
            readingOrder: 'rtl' as const,
            marginsMm: {
                leftMm: 6,
                topMm: 7,
                rightMm: 8,
                bottomMm: 9,
            },
            runOcrAfterCleanup: true,
            outputMode: 'bw' as const,
        };
        await saveScanCleanupPreferences(preferencesWithLegacyField, storage);
        const loaded = loadScanCleanupPreferences(storage);
        expect(loaded).toMatchObject({
            readingOrder: 'rtl',
            marginsMm: {
                leftMm: 6,
                topMm: 7,
                rightMm: 8,
                bottomMm: 9,
            },
        });
        expect(loaded).not.toHaveProperty('runOcrAfterCleanup');
        expect(loaded).not.toHaveProperty('outputMode');
        expect(JSON.parse(storage.get('evb.scanCleanup.settings.v1') ?? '{}')).not.toHaveProperty('outputMode');
        expect(JSON.parse(storage.get('evb.scanCleanup.settings.v1') ?? '{}')).not.toHaveProperty('runOcrAfterCleanup');
    });

    it('ignores a legacy global output mode and starts an unseen document at Auto', () => {
        const storage = memoryStorage();
        storage.set(
            'evb.scanCleanup.settings.v1',
            JSON.stringify({
                ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
                outputMode: 'bw',
            }),
        );

        expect(loadScanCleanupPreferences(storage)).not.toHaveProperty('outputMode');
        expect(loadScanCleanupDocumentOutputMode('new-document', storage)).toBe('auto');
    });

    it('restores output mode only for the same document', async () => {
        const storage = memoryStorage();

        await saveScanCleanupDocumentOutputMode('document-a', 'grayscale', storage);

        expect(loadScanCleanupDocumentOutputMode('document-a', storage)).toBe('grayscale');
        expect(loadScanCleanupDocumentOutputMode('document-b', storage)).toBe('auto');
    });

    it('migrates the legacy scalar preference to four equal margins', () => {
        const storage = memoryStorage();
        const legacyMarginKey = `margin${'Mm'}`;
        storage.set('evb.scanCleanup.settings.v1', JSON.stringify({[legacyMarginKey]: 12}));

        expect(loadScanCleanupPreferences(storage).marginsMm).toEqual({
            leftMm: 12,
            topMm: 12,
            rightMm: 12,
            bottomMm: 12,
        });
    });

    it('clamps each persisted margin independently', async () => {
        const storage = memoryStorage();
        await saveScanCleanupPreferences(
            {
                ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
                marginsMm: {
                    leftMm: -2,
                    topMm: 4,
                    rightMm: 30,
                    bottomMm: 10,
                },
            },
            storage,
        );

        expect(loadScanCleanupPreferences(storage).marginsMm).toEqual({
            leftMm: 0,
            topMm: 4,
            rightMm: 25,
            bottomMm: 10,
        });
    });

    it('round-trips four document margin values independently of page overrides', async () => {
        const storage = memoryStorage();
        const marginsMm = {
            leftMm: 1,
            topMm: 2,
            rightMm: 3,
            bottomMm: 4,
        };
        await saveScanCleanupDocumentMargins('document-a', marginsMm, storage);
        await saveScanCleanupDocumentOutputMode('document-a', 'color', storage);
        await saveScanCleanupDocumentOverrides(
            'document-a',
            {
                '2': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                    marginsMm: {
                        leftMm: 8,
                        topMm: 7,
                        rightMm: 6,
                        bottomMm: 5,
                    },
                },
            },
            storage,
        );

        expect(loadScanCleanupDocumentMargins('document-a', storage)).toEqual(marginsMm);
        expect(loadScanCleanupDocumentOverrides('document-a', storage)['2']).toMatchObject({
            rotationDegrees: 90,
            marginsMm: {
                leftMm: 8,
                topMm: 7,
                rightMm: 6,
                bottomMm: 5,
            },
        });
        await resetScanCleanupDocumentOverrides('document-a', storage);
        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual({});
        expect(loadScanCleanupDocumentMargins('document-a', storage)).toEqual(marginsMm);
        expect(loadScanCleanupDocumentOutputMode('document-a', storage)).toBe('color');
    });

    it('isolates per-document overrides and removes them on reset', async () => {
        const storage = memoryStorage();
        await saveScanCleanupDocumentOverrides(
            'document-a',
            {
                '2': {
                    rotationDegrees: 90,
                    layoutOverride: 'spread',
                    excluded: false,
                    manualSplit: {
                        xNormalized: 0.4,
                        rotationDegrees: 90,
                    },
                },
            },
            storage,
        );
        expect(loadScanCleanupDocumentOverrides('document-a', storage)['2']).toMatchObject({rotationDegrees: 90});
        expect(loadScanCleanupDocumentOverrides('document-b', storage)).toEqual({});
        await resetScanCleanupDocumentOverrides('document-a', storage);
        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual({});
    });

    it('keeps migration and reset writes within the document-entry bound', async () => {
        // Both writes stamp Date.now(); a fast machine gave them the same
        // millisecond. Fix the clock and move it once between the writes.
        vi.useFakeTimers({
            toFake: ['Date'],
            now: 1_000,
        });
        onTestFinished(() => {
            vi.useRealTimers();
        });
        const storage = memoryStorage();
        const currentDocument = 'document-0';
        const entries = Object.fromEntries(
            Array.from({length: 55}, (_, index) => [
                `document-${index}`,
                {
                    updatedAt: index,
                    ...(index === 0
                        ? {
                              documentRevision: 'revision-0',
                              marginsMm: {
                                  leftMm: 5,
                                  topMm: 5,
                                  rightMm: 5,
                                  bottomMm: 5,
                              },
                          }
                        : {}),
                    overrides:
                        index === 0 || index === 54
                            ? {
                                  '2': {
                                      rotationDegrees: 90,
                                      layoutOverride: 'spread',
                                      excluded: false,
                                      manualSplit: 320,
                                  },
                              }
                            : {},
                    ...(index === 0 || index === 54
                        ? {
                              rasterDimensionsByPage: {
                                  '2': {
                                      width: 1200,
                                      height: 800,
                                  },
                              },
                          }
                        : {}),
                },
            ]),
        );
        storage.set('evb.scanCleanup.documentOverrides.v1', JSON.stringify(entries));

        const beforeRead = storage.get('evb.scanCleanup.documentOverrides.v1');
        loadScanCleanupDocumentOverrides(currentDocument, storage);
        expect(storage.get('evb.scanCleanup.documentOverrides.v1')).toBe(beforeRead);
        await saveScanCleanupDocumentPreferences(
            currentDocument,
            {
                marginsMm: {
                    leftMm: 5,
                    topMm: 5,
                    rightMm: 5,
                    bottomMm: 5,
                },
            },
            storage,
        );
        const migrated = JSON.parse(storage.get('evb.scanCleanup.documentOverrides.v1') ?? '{}') as Record<
            string,
            {
                documentRevision?: string;
                updatedAt?: number;
            }
        >;
        expect(Object.keys(migrated)).toHaveLength(50);
        expect(migrated[currentDocument]).toEqual(expect.objectContaining({documentRevision: 'revision-0'}));
        expect(migrated[currentDocument]?.updatedAt).toBeGreaterThan(54);

        vi.advanceTimersByTime(1);
        await resetScanCleanupDocumentOverrides(currentDocument, storage);
        const reset = JSON.parse(storage.get('evb.scanCleanup.documentOverrides.v1') ?? '{}') as Record<
            string,
            {
                documentRevision?: string;
                updatedAt?: number;
            }
        >;
        expect(Object.keys(reset)).toHaveLength(50);
        expect(reset[currentDocument]).toEqual(expect.objectContaining({documentRevision: 'revision-0'}));
        expect(reset[currentDocument]?.updatedAt).toBeGreaterThan(migrated[currentDocument]?.updatedAt ?? 0);
    });

    it('persists concrete page output-mode overrides and prunes Auto', async () => {
        const storage = memoryStorage();
        await saveScanCleanupDocumentOverrides(
            'document-a',
            {
                '1': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                    outputModeOverride: 'mixed',
                },
                '2': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
            },
            storage,
        );

        const restored = loadScanCleanupDocumentOverrides('document-a', storage);
        expect(restored['1']).toEqual(expect.objectContaining({outputModeOverride: 'mixed'}));
        expect(restored['2']).not.toHaveProperty('outputModeOverride');
    });

    it('round-trips a document-wide page override without allocating page entries', async () => {
        const storage = memoryStorage();
        const defaults = createScanCleanupPageOverride({
            excluded: true,
            rotationDegrees: 90,
        });

        await saveScanCleanupDocumentPreferences(
            'million-page-document',
            {
                pageOverrideDefaults: defaults,
                overrides: {},
            },
            storage,
        );

        expect(loadScanCleanupDocumentPageOverrideDefaults('million-page-document', storage)).toEqual(defaults);
        expect(loadScanCleanupDocumentOverrides('million-page-document', storage)).toEqual({});

        await resetScanCleanupDocumentOverrides('million-page-document', storage);
        expect(loadScanCleanupDocumentPageOverrideDefaults('million-page-document', storage)).toBeNull();
    });

    it.each([true, false])('loads and drops retired guidance preference %s', async (dismissed) => {
        const storage = memoryStorage();
        const key = 'evb.scanCleanup.settings.v1';
        storage.set(key, JSON.stringify({readingOrder: 'rtl', firstRunGuidanceDismissed: dismissed}));
        const settings = loadScanCleanupPreferences(storage);
        expect(settings.readingOrder).toBe('rtl');
        expect(settings).not.toHaveProperty('firstRunGuidanceDismissed');
        await saveScanCleanupPreferences(settings, storage);
        expect(JSON.parse(storage.get(key) ?? '{}')).not.toHaveProperty('firstRunGuidanceDismissed');
    });

    it('persists Vue-reactive page overrides as plain JSON data', async () => {
        const storage = memoryStorage();
        const pageOverride = {
            rotationDegrees: 90 as const,
            layoutOverride: 'spread' as const,
            excluded: false,
            manualSplit: {
                xNormalized: 0.4,
                rotationDegrees: 90 as const,
            },
        };
        const overrides = reactive({'2': pageOverride});

        await expect(saveScanCleanupDocumentOverrides('document-a', overrides, storage)).resolves.toBeUndefined();
        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual({
            '2': {
                rotationDegrees: 90,
                layoutOverride: 'spread',
                excluded: false,
                manualSplit: {
                    xNormalized: 0.4,
                    rotationDegrees: 90,
                },
            },
        });
    });

    it('round-trips every page-override contract field through persistence', async () => {
        const storage = memoryStorage();
        const fullyPopulatedFields = {
            rotationDegrees: 90,
            layoutOverride: 'spread',
            excluded: true,
            manualSplit: {
                xNormalized: 0.4,
                rotationDegrees: 90,
            },
            manualSkewDegrees: 1.25,
            outputModeOverride: 'color',
            manualContentBoxes: {
                left: {
                    xNormalized: 0.1,
                    yNormalized: 0.2,
                    widthNormalized: 0.3,
                    heightNormalized: 0.4,
                    rotationDegrees: 90,
                },
            },
            manualZones: {
                picture: [
                    {
                        layer: 'painter2',
                        polygon: {
                            points: [
                                {
                                    xNormalized: 0.1,
                                    yNormalized: 0.1,
                                },
                                {
                                    xNormalized: 0.4,
                                    yNormalized: 0.1,
                                },
                                {
                                    xNormalized: 0.4,
                                    yNormalized: 0.4,
                                },
                            ],
                            rotationDegrees: 90,
                        },
                    },
                ],
                fill: [
                    {
                        points: [
                            {
                                xNormalized: 0.5,
                                yNormalized: 0.5,
                            },
                            {
                                xNormalized: 0.8,
                                yNormalized: 0.5,
                            },
                            {
                                xNormalized: 0.8,
                                yNormalized: 0.8,
                            },
                        ],
                        rotationDegrees: 90,
                    },
                ],
            },
            marginsMm: {
                leftMm: 1,
                topMm: 2,
                rightMm: 3,
                bottomMm: 4,
            },
            placementOverrides: {left: 'bottom-right'},
        } satisfies Required<IScanCleanupPageOverride>;
        const expected = createScanCleanupPageOverride(fullyPopulatedFields);

        await saveScanCleanupDocumentPreferences('document-all-fields', {overrides: {'1': expected}}, storage);
        const restored = loadScanCleanupDocumentOverrides('document-all-fields', storage)['1'];

        expect(restored).toEqual(expected);
        expect(Object.keys(restored!).sort()).toEqual(Object.keys(expected).sort());
    });

    it('migrates legacy pixel overrides with known 150-DPI raster dimensions', () => {
        const storage = memoryStorage();
        storage.set(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                'document-a': {
                    updatedAt: 1,
                    rasterDimensionsByPage: {
                        '2': {
                            width: 1200,
                            height: 800,
                        },
                    },
                    overrides: {
                        '2': {
                            rotationDegrees: 90,
                            layoutOverride: 'spread',
                            excluded: false,
                            manualSplit: 320,
                            manualContentBoxes: {
                                left: {
                                    x: 80,
                                    y: 120,
                                    width: 400,
                                    height: 600,
                                },
                            },
                        },
                    },
                },
            }),
        );

        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual({
            '2': {
                rotationDegrees: 90,
                layoutOverride: 'spread',
                excluded: false,
                manualSplit: {
                    xNormalized: 0.4,
                    rotationDegrees: 90,
                },
                manualContentBoxes: {
                    left: {
                        xNormalized: 0.1,
                        yNormalized: 0.1,
                        widthNormalized: 0.5,
                        heightNormalized: 0.5,
                        rotationDegrees: 90,
                    },
                },
            },
        });
    });

    it('drops legacy pixel geometry when its 150-DPI raster dimensions are unavailable', () => {
        const storage = memoryStorage();
        storage.set(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                'document-a': {
                    updatedAt: 1,
                    overrides: {
                        '2': {
                            rotationDegrees: 0,
                            layoutOverride: 'single',
                            excluded: false,
                            manualSplit: 480,
                            manualContentBoxes: {
                                full: {
                                    x: 10,
                                    y: 20,
                                    width: 300,
                                    height: 500,
                                },
                            },
                        },
                    },
                },
            }),
        );

        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual({
            '2': {
                rotationDegrees: 0,
                layoutOverride: 'single',
                excluded: false,
                manualSplit: null,
            },
        });
    });

    it('converts reactive cleanup options into structured-clone-safe data', () => {
        const options = reactive({
            ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
            outputMode: DEFAULT_SCAN_CLEANUP_DOCUMENT_OUTPUT_MODE,
            pageOverrides: {
                '2': {
                    rotationDegrees: 90 as const,
                    layoutOverride: 'spread' as const,
                    excluded: false,
                    manualSplit: null,
                },
            },
        });

        const plainOptions = toPlainScanCleanupOptions(options);

        expect(() => structuredClone(plainOptions)).not.toThrow();
        expect(plainOptions.pageOverrides['2']).toEqual({
            rotationDegrees: 90,
            layoutOverride: 'spread',
            excluded: false,
            manualSplit: null,
        });
    });

    it('migrates persisted manual split positions into the safe cutter interval', () => {
        const storage = memoryStorage();
        storage.set(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                'document-a': {
                    overrides: Object.fromEntries(
                        [0, 0.019, 0.02, 0.5, 0.98, 0.981, 1].map((xNormalized, index) => [
                            String(index + 1),
                            {
                                rotationDegrees: (index % 4) * 90,
                                layoutOverride: 'spread',
                                excluded: false,
                                manualSplit: {
                                    xNormalized,
                                    rotationDegrees: (index % 4) * 90,
                                },
                            },
                        ]),
                    ),
                },
            }),
        );

        const overrides = loadScanCleanupDocumentOverrides('document-a', storage);
        expect(Object.values(overrides).map((override) => override.manualSplit?.xNormalized)).toEqual([
            0.02, 0.02, 0.02, 0.5, 0.98, 0.98, 0.98,
        ]);
        expect(loadScanCleanupDocumentOverrides('document-a', storage)).toEqual(overrides);
    });

    it('projects legacy defaults without writing, then normalizes them with the next document mutation', async () => {
        const storage = memoryStorage();
        storage.set(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                'document-a': {
                    updatedAt: 1,
                    documentRevision: 'revision-1',
                    pageOverrideDefaults: {
                        rotationDegrees: 270,
                        layoutOverride: 'spread',
                        excluded: false,
                        manualSplit: {
                            xNormalized: 1,
                            rotationDegrees: 270,
                        },
                    },
                },
            }),
        );

        const beforeRead = storage.get('evb.scanCleanup.documentOverrides.v1');
        expect(loadScanCleanupDocumentPageOverrideDefaults('document-a', storage)?.manualSplit).toEqual({
            xNormalized: 0.98,
            rotationDegrees: 270,
        });
        expect(storage.get('evb.scanCleanup.documentOverrides.v1')).toBe(beforeRead);
        await saveScanCleanupDocumentPreferences('document-a', {outputMode: 'color'}, storage);
        expect(JSON.parse(storage.get('evb.scanCleanup.documentOverrides.v1') ?? '{}')['document-a']).toEqual(
            expect.objectContaining({
                documentRevision: 'revision-1',
                updatedAt: expect.any(Number),
                pageOverrideDefaults: expect.objectContaining({
                    manualSplit: {
                        xNormalized: 0.98,
                        rotationDegrees: 270,
                    },
                }),
            }),
        );
        expect(JSON.parse(storage.get('evb.scanCleanup.documentOverrides.v1') ?? '{}')['document-a'].updatedAt).toBeGreaterThan(1);
    });

    it('falls back safely from malformed persisted values', () => {
        const storage: IScanCleanupPreferenceStorage = {
            get: () => '{bad json',
            set: () => undefined,
        };
        expect(loadScanCleanupPreferences(storage)).toEqual(DEFAULT_SCAN_CLEANUP_PREFERENCES);
    });

    it('rejects non-finite persisted numeric preferences', () => {
        const storage = memoryStorage();
        storage.set('evb.scanCleanup.settings.v1', '{"thickness":1e400,"marginsMm":{"leftMm":1e400}}');

        expect(loadScanCleanupPreferences(storage)).toMatchObject({
            thickness: DEFAULT_SCAN_CLEANUP_PREFERENCES.thickness,
            marginsMm: DEFAULT_SCAN_CLEANUP_PREFERENCES.marginsMm,
        });
    });

    it('rejects non-finite numeric preferences before persistence', async () => {
        const storage = memoryStorage();

        await expect(
            saveScanCleanupPreferences(
                {
                    ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
                    marginsMm: {
                        ...DEFAULT_SCAN_CLEANUP_PREFERENCES.marginsMm,
                        leftMm: Number.NaN,
                    },
                },
                storage,
            ),
        ).rejects.toThrow('finite numeric values');
        expect(storage.get('evb.scanCleanup.settings.v1')).toBeNull();
    });

    it('rejects non-finite override geometry before persistence', async () => {
        const storage = memoryStorage();
        await expect(
            saveScanCleanupDocumentOverrides(
                'document-a',
                {
                    '1': {
                        rotationDegrees: 0,
                        layoutOverride: 'spread',
                        excluded: false,
                        manualSplit: {
                            xNormalized: Number.POSITIVE_INFINITY,
                            rotationDegrees: 0,
                        },
                    },
                },
                storage,
            ),
        ).rejects.toThrow('manual split x');
        expect(storage.get('evb.scanCleanup.documentOverrides.v1')).toBeNull();
    });
});
