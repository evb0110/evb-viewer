import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import { PRIVATE_OCR_BOOKS_SCHEMA, validateSamplePages, verifyBookSamples } from '@scripts/ocrLanguageBookBenchmark';

function fixture() {
    return {
        version: 1,
        manualLabels: true,
        heldOut: true,
        books: Array.from({ length: 24 }, (_, index) => ({
            id: 'B' + String(index + 1).padStart(2, '0'),
            sha256: String(index).padStart(64, '0'),
            primary: 'eng',
            secondary: 'fra',
        })),
    };
}

describe('private OCR holdout', () => {
    it('requires 24 distinct anonymous, manually labelled held-out books', () => {
        const value = fixture();
        expect(v.safeParse(PRIVATE_OCR_BOOKS_SCHEMA, value).success).toBe(true);
        for (const patch of [
            { heldOut: false },
            { manualLabels: false },
            { books: value.books.slice(1) },
            { books: [value.books[0], ...value.books.slice(0, 23)] },
        ]) {
            expect(v.safeParse(PRIVATE_OCR_BOOKS_SCHEMA, { ...value, ...patch }).success).toBe(false);
        }
    });
    it('refuses unbounded raster geometry before launching the renderer', () => {
        const bounded = ['Pages: 6', ...Array.from({ length: 6 }, (_, i) => 'Page    ' + (i + 1) + ' size:  612 x 792 pts')].join('\n');
        expect(() => validateSamplePages(bounded)).not.toThrow();
        for (const bad of [
            bounded.replace('612', '12000'),
            bounded.replace('792', '0'),
            bounded.replace('Pages: 6', 'Pages: 7'),
            bounded.replace('1 size', '2 size'),
        ]) {
            expect(() => validateSamplePages(bad)).toThrow('bounded');
        }
    });
    it('accepts no arbitrary path, duplicate bytes or model-only code', () => {
        for (const patch of [
            { id: '../bad' },
            { path: 'book.pdf' },
            { sha256: fixture().books[1]!.sha256 },
            { primary: 'lat_dictionary' },
            { secondary: 'eng' },
        ]) {
            const value = fixture();
            Object.assign(value.books[0]!, patch);
            expect(v.safeParse(PRIVATE_OCR_BOOKS_SCHEMA, value).success).toBe(false);
        }
    });
    it('refuses manifests placed inside the checkout', async () => {
        const prevCi = process.env.CI;
        const prevGha = process.env.GITHUB_ACTIONS;
        delete process.env.CI;
        delete process.env.GITHUB_ACTIONS;
        try {
            await expect(verifyBookSamples(resolve('scripts/manifest.json'))).rejects.toThrow('outside the checkout');
        } finally {
            if (prevCi !== undefined) {
                process.env.CI = prevCi;
            }
            if (prevGha !== undefined) {
                process.env.GITHUB_ACTIONS = prevGha;
            }
        }
    });
});
