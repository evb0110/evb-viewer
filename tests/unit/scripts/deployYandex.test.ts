import {describe, expect, it} from 'vitest';
import {BROWSER_OCR_ENGINE_REVISION} from '@contracts/browserOcrEngine';
import {isPublishedToMirror, publicVerificationAssets, publishBuild} from '../../../scripts/deployYandex';

const ENGINE_MODULE = `wasm/evb-tesseract-${BROWSER_OCR_ENGINE_REVISION}.mjs`;
const ENGINE_BINARY = `wasm/evb-tesseract-${BROWSER_OCR_ENGINE_REVISION}.wasm`;

describe('Yandex mirror public verification', () => {
    it('checks each engine factory module with its WebAssembly binary and the hashed bundles before the home page switches', () => {
        const keys = [
            'index.html',
            ENGINE_MODULE,
            ENGINE_BINARY,
            'wasm/evb-djvulibre.mjs',
            'wasm/evb-djvulibre.wasm',
            'pdfjs/web/viewer.mjs',
            '_nuxt/entry.abc123.js',
            '_nuxt/entry.abc123.css',
            'ocr-models/eng.traineddata',
        ];

        const verified = publicVerificationAssets(keys.map((key) => ({key}))).map((asset) => asset.key);

        expect(new Set(verified)).toEqual(
            new Set([ENGINE_MODULE, ENGINE_BINARY, 'wasm/evb-djvulibre.mjs', 'wasm/evb-djvulibre.wasm', '_nuxt/entry.abc123.js']),
        );
    });

    it('leaves the mutable OCR engine keys out of the mirror and publishes the file-backed image combiner', () => {
        expect(isPublishedToMirror('wasm/evb-pdf-image-combine-host.wasm')).toBe(true);
        expect(isPublishedToMirror('wasm/evb-pdf-image-combine.wasm')).toBe(true);
        expect(isPublishedToMirror('wasm/evb-tesseract.mjs')).toBe(false);
        expect(isPublishedToMirror('wasm/evb-tesseract.wasm')).toBe(false);
        expect(isPublishedToMirror(ENGINE_MODULE)).toBe(true);
        expect(isPublishedToMirror(ENGINE_BINARY)).toBe(true);
    });

    it('publishes the home page only after the public host serves the revisioned engine pair', async () => {
        const events: string[] = [];
        await publishBuild(
            ['index.html', '_nuxt/entry.abc123.js', ENGINE_MODULE, ENGINE_BINARY].map((key) => ({key})),
            {
                upload: async ({key}) => {
                    events.push(`upload ${key}`);
                },
                verify: async ({key}) => {
                    events.push(`verify ${key}`);
                },
                publishIndex: async ({key}) => {
                    events.push(`publish ${key}`);
                },
            },
        );

        const publishedAt = events.indexOf('publish index.html');
        expect(publishedAt).toBe(events.length - 1);
        for (const key of [ENGINE_MODULE, ENGINE_BINARY]) {
            expect(events.indexOf(`upload ${key}`)).toBeGreaterThanOrEqual(0);
            expect(events.indexOf(`upload ${key}`)).toBeLessThan(events.indexOf(`verify ${key}`));
            expect(events.indexOf(`verify ${key}`)).toBeLessThan(publishedAt);
        }
        expect(events).not.toContain('upload index.html');
    });

    it('keeps the previous home page when the public host does not serve the engine module', async () => {
        const published: string[] = [];
        await expect(
            publishBuild(
                ['index.html', ENGINE_MODULE, ENGINE_BINARY].map((key) => ({key})),
                {
                    upload: async () => {},
                    verify: async ({key}) => {
                        if (key === ENGINE_MODULE) {
                            throw new Error(`Public asset mismatch: ${key}`);
                        }
                    },
                    publishIndex: async ({key}) => {
                        published.push(key);
                    },
                },
            ),
        ).rejects.toThrow(`Public asset mismatch: ${ENGINE_MODULE}`);
        expect(published).toEqual([]);
    });
});
