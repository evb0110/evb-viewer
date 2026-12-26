import { describe, expect, it } from 'vitest';
import { DEFAULT_SETTINGS, migrateSettings, sanitizeSettings } from '@contracts/settings';

describe('settings-sanitizer', () => {
    it('retains only valid updater-managed choices without changing the settings schema', () => {
        expect(migrateSettings({ version: 2, updateChannel: 'nightly' })).toMatchObject({ version: 2, updateChannel: 'nightly' });
        expect(migrateSettings({ version: 2, updateChannel: 'stable' }).updateChannel).toBe('stable');
        expect(migrateSettings({ version: 2, updateChannel: 'preview' })).not.toHaveProperty('updateChannel');
        expect(sanitizeSettings({})).not.toHaveProperty('updateChannel');
    });

    it('keeps pen tablet settings only when they are valid', () => {
        expect(sanitizeSettings({ penTabletMode: true, penPressure: 'strong' })).toMatchObject({
            penTabletMode: true,
            penPressure: 'strong',
        });
        expect(sanitizeSettings({ penTabletMode: 'yes', penPressure: 'max' })).not.toHaveProperty('penTabletMode');
        expect(sanitizeSettings({ penPressure: 'max' })).not.toHaveProperty('penPressure');
    });

    it('requires a finite settings version', () => {
        expect(sanitizeSettings({ version: Number.POSITIVE_INFINITY }).version).toBe(DEFAULT_SETTINGS.version);
        expect(sanitizeSettings({ version: Number.NaN }).version).toBe(DEFAULT_SETTINGS.version);
        expect(sanitizeSettings({ version: -1.5 }).version).toBe(-1.5);
    });

    it('migrates version one settings and preserves unknown storage fields', () => {
        expect(
            migrateSettings({
                version: 1,
                authorName: 'Alice',
                futureSetting: { enabled: true },
            }),
        ).toMatchObject({
            version: DEFAULT_SETTINGS.version,
            authorName: 'Alice',
            futureSetting: { enabled: true },
        });
    });

    it('normalizes invalid locale/theme and trims skipped update version', () => {
        expect(
            sanitizeSettings({
                version: 1,
                authorName: 'Bob',
                theme: 'midnight' as 'light',
                locale: 'xx' as 'en',
                skippedUpdateVersion: '  1.2.3  ',
                suppressDefaultViewerPrompt: true,
            }),
        ).toEqual({
            ...DEFAULT_SETTINGS,
            version: 1,
            authorName: 'Bob',
            theme: 'light',
            locale: 'en',
            skippedUpdateVersion: '1.2.3',
            suppressDefaultViewerPrompt: true,
        });
    });

    it('falls back to auto for an invalid performance mode', () => {
        expect(sanitizeSettings({ performanceMode: 'turbo' as never }).performanceMode).toBe('auto');
        expect(sanitizeSettings({ performanceMode: 42 as never }).performanceMode).toBe('auto');
    });

    it('discards resolved tier fields that are not part of the settings shape', () => {
        const sanitized = sanitizeSettings({
            performanceMode: 'low',
            tier: 'high',
            detectedTier: 'high',
            resolvedTier: 'high',
        } as never);
        expect(sanitized.performanceMode).toBe('low');
        expect(sanitized).not.toHaveProperty('tier');
        expect(sanitized).not.toHaveProperty('detectedTier');
        expect(sanitized).not.toHaveProperty('resolvedTier');
    });

    it('defaults closed-document restoration to true while respecting explicit boolean false', () => {
        expect(DEFAULT_SETTINGS.rememberDocumentView).toBe(true);
        for (const raw of [undefined, {}, { rememberDocumentView: true }, { rememberDocumentView: 'false' }]) {
            expect(sanitizeSettings(raw).rememberDocumentView).toBe(true);
        }
        expect(migrateSettings({ version: 1 }).rememberDocumentView).toBe(true);
        expect(sanitizeSettings({ rememberDocumentView: false }).rememberDocumentView).toBe(false);
    });

    it('only enables page width equalization for an explicit boolean opt-in', () => {
        expect(DEFAULT_SETTINGS.equalizePageWidths).toBe(false);
        for (const raw of [undefined, {}, { equalizePageWidths: false }, { equalizePageWidths: 'true' }, { equalizePageWidths: 1 }]) {
            expect(sanitizeSettings(raw).equalizePageWidths).toBe(false);
        }
        expect(migrateSettings({ version: 1 }).equalizePageWidths).toBe(false);
        expect(sanitizeSettings({ equalizePageWidths: true }).equalizePageWidths).toBe(true);
    });

    it('normalizes the optional client diagnostics preference to unknown', () => {
        expect(DEFAULT_SETTINGS.clientDiagnosticsPreference).toBe('unknown');
        expect(sanitizeSettings({}).clientDiagnosticsPreference).toBe('unknown');
        expect(sanitizeSettings({ clientDiagnosticsPreference: 'granted' }).clientDiagnosticsPreference).toBe('granted');
        expect(sanitizeSettings({ clientDiagnosticsPreference: 'unsupported' }).clientDiagnosticsPreference).toBe('unknown');
        expect(sanitizeSettings({ clientDiagnosticsPreference: false }).clientDiagnosticsPreference).toBe('unknown');
    });

    it('trims and clamps unbounded string settings', () => {
        expect(
            sanitizeSettings({
                authorName: `  ${'A'.repeat(300)}  `,
                skippedUpdateVersion: `  ${'1'.repeat(160)}  `,
            }),
        ).toMatchObject({
            authorName: 'A'.repeat(256),
            skippedUpdateVersion: '1'.repeat(128),
        });
    });
});
