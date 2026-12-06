import {describe, expect, it} from 'vitest';
import {assertNoPackagedRendererFailures, assertNoRetiredNativeToolRequests} from '@scripts/release/assertNoPackagedRendererFailures';

describe('packaged core PDF smoke renderer failure policy', () => {
    it('fails the packaged smoke for console and page errors', () => {
        expect(() =>
            assertNoPackagedRendererFailures([
                '[packaged-renderer:error] failed to load workspace',
                '[packaged-renderer:pageerror] Error: render crashed',
            ]),
        ).toThrow(/reported 2 error\(s\).*failed to load workspace.*render crashed/su);
    });

    it('rejects product logs referencing retired native tools while allowing shipped WASM modules', () => {
        expect(() =>
            assertNoRetiredNativeToolRequests([
                'loaded evb-scan-cleanup.wasm and evb-scan-cleanup-threads.wasm',
                'loaded evb-pdf-image-combine-host.wasm',
            ]),
        ).not.toThrow();
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftoppm ENOENT'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['exec evb-scan-cleanup --manifest foo.json'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftotext.exe failed'])).toThrow(/retired native tool/u);
    });
});
