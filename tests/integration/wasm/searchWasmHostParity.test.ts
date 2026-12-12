import { expect, it } from 'vitest';
import { createPdfSearchWasmRunner } from '@electron/features/search/pdfSearchWasmRunner';
import { decodePdfSearchJsonOutput, encodePdfSearchWasmRequest } from '@contracts/searchIndexWire';
import type { TBrowserSearchWorkerResponse } from '@app/platform/browser-api/browserSearchWorker.types';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { loadStagedWasmFixture } from '../stagedWasmFixture';
import { installBrowserWasmHostShim } from './browserWasmHostShim';

it('agrees on UTF-16 match offsets and replays a query after the guest refuses a truncated frame', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-search.wasm');
    const desktop = createPdfSearchWasmRunner(module);
    const browser = installBrowserWasmHostShim(() => '.', [browserWasmPath('evb-pdf-search.wasm')]);
    try {
        const match = await browser.worker<TBrowserSearchWorkerResponse>(() => import('@app/platform/browser-api/browserSearch.worker'));
        const text = '😀 café / 猫 / CAFÉ';
        const query = 'café|猫';
        const options = { matchCase: false, useRegex: true, wholeWord: false };
        const maxMatches = 10;
        const request = encodePdfSearchWasmRequest({ op: 'matchPage', query, ...options, maxMatches }, new TextEncoder().encode(text));
        const expected = {
            matches: [
                { pageMatchIndex: 0, startOffset: 3, endOffset: 7 },
                { pageMatchIndex: 1, startOffset: 10, endOffset: 11 },
                { pageMatchIndex: 2, startOffset: 14, endOffset: 18 },
            ],
            matchCount: 3,
            truncated: false,
        };
        const clean = decodePdfSearchJsonOutput(desktop.run(request));
        expect(clean).toEqual(expected);

        const reply = await match({ type: 'matchPageText', payload: { text, query, options, maxMatches } });
        if (!('ok' in reply) || !reply.ok || reply.type !== 'matchPageText') {
            throw new Error(`Unexpected worker reply ${JSON.stringify(reply)}`);
        }
        const { matchingMs, ...browserResult } = reply.data;
        expect(matchingMs).toBeGreaterThanOrEqual(0);
        expect(browserResult).toEqual(clean);

        // The header is intact. Removing the last byte splits the final UTF-8 code point in the guest payload.
        expect(() => desktop.run(request.subarray(0, -1))).toThrow(
            expect.objectContaining({ code: 'invalid-request', message: 'Match page payload is not valid UTF-8' }),
        );
        expect(decodePdfSearchJsonOutput(desktop.run(request))).toEqual(clean);
    } finally {
        browser.dispose();
        desktop.dispose();
    }
});
