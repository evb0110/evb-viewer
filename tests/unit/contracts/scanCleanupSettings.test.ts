import { describe, expect, it } from 'vitest';
import {
    createDefaultScanCleanupSettingsFile,
    decodeScanCleanupSettingsFile,
    decodeScanCleanupSettingsFileWithDiagnostics,
    SCAN_CLEANUP_SETTINGS_SCHEMA_VERSION,
} from '@contracts/scan-cleanup/scanCleanupSettings';

const pageOverride = {
    rotationDegrees: 0,
    layoutOverride: 'auto',
    excluded: false,
    manualSplit: null,
};

describe('scan-cleanup settings file decoder', () => {
    it('migrates the pre-ink schema: its un-chosen top-center becomes ink, explicit choices survive', () => {
        const base = createDefaultScanCleanupSettingsFile();
        const preInk = (pageAlignment: string) => ({
            ...base,
            schemaVersion: 1,
            settings: {
                ...base.settings,
                pageAlignment,
            },
        });
        expect(decodeScanCleanupSettingsFile(preInk('top-center'))).toMatchObject({
            schemaVersion: SCAN_CLEANUP_SETTINGS_SCHEMA_VERSION,
            settings: { pageAlignment: 'ink' },
        });
        expect(decodeScanCleanupSettingsFile(preInk('bottom-right')).settings.pageAlignment).toBe('bottom-right');
        // Schema 2 already knows `ink`, so a stored top-center is a real choice.
        expect(
            decodeScanCleanupSettingsFile({
                ...preInk('top-center'),
                schemaVersion: SCAN_CLEANUP_SETTINGS_SCHEMA_VERSION,
            }).settings.pageAlignment,
        ).toBe('top-center');
        expect(() =>
            decodeScanCleanupSettingsFile({
                ...base,
                schemaVersion: 0,
            }),
        ).toThrow('Unsupported scan-cleanup settings schema version: 0');
    });

    it('drops one corrupt document entry while preserving valid siblings', () => {
        const validOverrides = { '1': pageOverride };
        const firstValidHash = 'a'.repeat(64);
        const corruptHash = 'b'.repeat(64);
        const secondValidHash = 'c'.repeat(64);

        const decoded = decodeScanCleanupSettingsFile({
            ...createDefaultScanCleanupSettingsFile(),
            documentOverrides: {
                [firstValidHash]: {
                    overrides: validOverrides,
                    lastUsedAtMs: 10,
                },
                [corruptHash]: {
                    overrides: { '01': pageOverride },
                    lastUsedAtMs: 20,
                },
                [secondValidHash]: {
                    outputMode: 'grayscale',
                    lastUsedAtMs: 30,
                },
            },
        });

        expect(decoded.documentOverrides).toEqual({
            [firstValidHash]: {
                overrides: validOverrides,
                lastUsedAtMs: 10,
            },
            [secondValidHash]: {
                outputMode: 'grayscale',
                lastUsedAtMs: 30,
            },
        });
    });

    it('drops retired global layoutMode without flagging repair and preserves per-document layoutMode', () => {
        const hash = 'a'.repeat(64);
        const base = createDefaultScanCleanupSettingsFile();
        const decoded = decodeScanCleanupSettingsFileWithDiagnostics({
            ...base,
            settings: {
                ...base.settings,
                layoutMode: 'force-two-page',
            },
            documentOverrides: {
                [hash]: {
                    layoutMode: 'force-two-page',
                    lastUsedAtMs: 10,
                },
            },
        });

        expect(decoded.repaired).toBe(false);
        expect(decoded.settingsFile.settings).not.toHaveProperty('layoutMode');
        expect(decoded.settingsFile.documentOverrides[hash]).toEqual({
            layoutMode: 'force-two-page',
            lastUsedAtMs: 10,
        });
    });
});
