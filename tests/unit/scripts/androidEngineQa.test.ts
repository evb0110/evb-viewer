import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { GlobalFonts } from '@napi-rs/canvas';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { expect, it } from 'vitest';
import corpus from '@scripts/fixtures/ocr-quality-corpus.json';
import { renderCorpusImage } from '@scripts/ocrLanguageQualityFixtures.mjs';

it('qualifies every legacy OCR case against the original desktop RGB pixels and language order', () => {
    const root = mkdtempSync(join(tmpdir(), 'android-engine-'));
    try {
        execFileSync(process.execPath, ['--import', 'tsx', 'scripts/android/generateEngineQa.mjs', root], {
            env: { ...process.env, TSX_TSCONFIG_PATH: 'tsconfig.base.json' },
        });
        const recipes = JSON.parse(readFileSync(join(root, 'debug', 'engine-recipes.json'), 'utf8'));
        expect(recipes).toHaveLength(corpus.length);
        const font = GlobalFonts.registerFromPath('tests/fixtures/fonts/liberation-sans/LiberationSans-Regular.ttf', 'EvbOcrCorpus');
        expect(font).toBeTruthy();
        for (const [index, entry] of corpus.entries()) {
            const { width, height, channels, data } = decode(renderCorpusImage(entry, index));
            expect([width, height, channels]).toEqual([1440, 480, 3]);
            const expected = Buffer.concat([Buffer.from('P6\n1440 480\n255\n'), Buffer.from(data)]);
            expect(readFileSync(join(root, 'androidTest', `page-${index}.ppm`)).equals(expected)).toBe(true);
            expect(recipes[index]).toMatchObject({ id: entry.id, pass: { languages: entry.language.split('+') } });
        }
    } finally {
        rmSync(root, { recursive: true, force: true });
    }
});
