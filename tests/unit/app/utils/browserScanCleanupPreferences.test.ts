import { afterEach, describe, expect, it, vi } from 'vitest';
import { loadScanCleanupDocumentEntry } from '@app/utils/browserScanCleanupPreferences';

describe('document Scan Cleanup preferences', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    it('reads one coherent stored entry for all five settings', () => {
        const override = { rotationDegrees: 90, layoutOverride: 'auto', excluded: false, manualSplit: null };
        const marginsMm = { leftMm: 1, topMm: 2, rightMm: 3, bottomMm: 4 };
        const raw = JSON.stringify({
            book: {
                overrides: { '1': override },
                pageOverrideDefaults: override,
                marginsMm,
                layoutMode: 'force-single',
                outputMode: 'grayscale',
                updatedAt: 123,
            },
        });
        const storage = { get: vi.fn(() => raw), set: vi.fn() };
        expect(loadScanCleanupDocumentEntry('book', storage)).toMatchObject({
            overrides: { '1': override },
            pageOverrideDefaults: override,
            marginsMm,
            layoutMode: 'force-single',
            outputMode: 'grayscale',
            lastUsedAtMs: 123,
        });
        expect(storage.get).toHaveBeenCalledTimes(1);
        expect(storage.set).not.toHaveBeenCalled();
    });

    it('retries failed document writes, preserves edits made during an in-flight retry, and flushes on pagehide', async () => {
        vi.useFakeTimers();
        vi.resetModules();
        const stored = new Map<string, string>();
        let failuresRemaining = 2;
        const pagehideListeners: Array<() => void> = [];
        vi.stubGlobal('window', {
            localStorage: {
                getItem: (key: string) => stored.get(key) ?? null,
                setItem: (key: string, value: string) => {
                    if (failuresRemaining-- > 0) {
                        throw new DOMException('Storage full', 'QuotaExceededError');
                    }
                    stored.set(key, value);
                },
            },
            addEventListener: (event: string, listener: () => void) => event === 'pagehide' && pagehideListeners.push(listener),
        });
        const store = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        await store.scheduleScanCleanupDocumentPreferencesInStore(null, 'doc-retry', { layoutMode: 'force-single' });
        await expect(store.flushScanCleanupDocumentPreferencesStore()).rejects.toThrow();

        await vi.advanceTimersByTimeAsync(1_000);
        vi.advanceTimersByTime(2_000);
        await store.scheduleScanCleanupDocumentPreferencesInStore(null, 'doc-retry', { outputMode: 'grayscale' });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(pagehideListeners.length).toBeGreaterThan(0);
        pagehideListeners.forEach((listener) => listener());
        await Promise.resolve();
        await Promise.resolve();
        expect(loadScanCleanupDocumentEntry('doc-retry')).toMatchObject({ layoutMode: 'force-single', outputMode: 'grayscale' });
    });
});
