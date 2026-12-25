import { describe, expect, it, vi } from 'vitest';
import { loadScanCleanupDocumentEntry } from '@app/utils/browserScanCleanupPreferences';

describe('document Scan Cleanup preferences', () => {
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
});
