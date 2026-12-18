import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it } from 'vitest';
import { LOCALE_MESSAGES } from '@i18n-app';
import { LOCALE_CODES } from '@i18n-core';
import { generateAndroidStrings } from '@scripts/android/generateAndroidStrings';

it('generates Android resources for every app locale, including regional qualifiers', () => {
    const directory = mkdtempSync(join(tmpdir(), 'android-strings-'));
    try {
        generateAndroidStrings(directory);
        for (const code of LOCALE_CODES) {
            const folder = code === 'en' ? 'values' : code === 'pt-BR' ? 'values-pt-rBR' : `values-${code}`;
            const xml = readFileSync(join(directory, folder, 'strings.xml'), 'utf8');
            expect(xml).toContain(LOCALE_MESSAGES[code].androidShell.engineChannel);
            expect(xml).toContain('name="unsupported_webview"');
            const { engineReview, engineReviewUnavailable } = LOCALE_MESSAGES[code].androidShell;
            expect(xml).toContain('name="engine_review_unavailable"');
            expect(engineReviewUnavailable).not.toBe(engineReview);
            expect(xml).toContain(LOCALE_MESSAGES[code].updates.downloadingTitle);
            expect(xml.match(/<string /gu)).toHaveLength(Object.keys(LOCALE_MESSAGES[code].androidShell).length + 2);
        }
    } finally {
        rmSync(directory, { recursive: true, force: true });
    }
});
