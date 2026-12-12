import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { normalizeExistingPath } from '@electron/utils/normalizeExistingPath';
import { isDjvuPath, isPdfPath, isSupportedOpenPath } from '@electron/image/pdfConversion';

let tempRoot = '';

describe('native path identity', () => {
    beforeEach(() => {
        tempRoot = mkdtempSync(join(tmpdir(), 'evb-path-encoding-test-'));
    });

    afterEach(() => {
        rmSync(tempRoot, {
            force: true,
            recursive: true,
        });
    });

    it('does not substitute a decoded sibling for an absent native path', () => {
        const sibling = join(tempRoot, 'missing name.pdf');
        writeFileSync(sibling, new Uint8Array([1]));

        expect(normalizeExistingPath(join(tempRoot, 'missing%20name.pdf'))).toBeNull();
    });

    it('preserves exact physical paths with percent characters and trailing spaces', () => {
        const filePath = join(tempRoot, '100% Гиргас .pdf ');
        writeFileSync(filePath, new Uint8Array([1]));

        expect(normalizeExistingPath(filePath)).toBe(filePath);
        expect(normalizeExistingPath(encodeURI(filePath))).toBeNull();
    });

    it('classifies literal quote suffixes consistently without resolving a different filename', () => {
        expect(isPdfPath('/tmp/"quoted.PDF"')).toBe(true);
        expect(isDjvuPath("/tmp/'quoted.djvu'\u00a0")).toBe(true);
        for (const suffix of ['pdf', 'djvu', 'djv', 'png', 'jpg', 'jpeg', 'jp2', 'tif', 'tiff', 'bmp', 'webp', 'gif']) {
            expect(isSupportedOpenPath(`/tmp/"quoted.${suffix}"`)).toBe(true);
            expect(isSupportedOpenPath(`/tmp/file.${suffix}.exe`)).toBe(false);
        }
        if (process.platform !== 'win32') {
            const requested = join(tempRoot, '"quoted.pdf"');
            writeFileSync(requested, 'exact quoted file');
            writeFileSync(join(tempRoot, 'quoted.pdf'), 'sibling');
            expect(normalizeExistingPath(requested)).toBe(requested);
        }
    });

    it('keeps the opened symlink spelling and Unicode filename', () => {
        const target = join(tempRoot, 'café.pdf');
        const requested = join(tempRoot, 'Гиргас-link.pdf');
        writeFileSync(target, 'document');
        symlinkSync(target, requested);

        expect(normalizeExistingPath(requested)).toBe(requested);
    });
});
