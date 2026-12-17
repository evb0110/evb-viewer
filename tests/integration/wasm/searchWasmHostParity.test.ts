import { instantiateNativeWasmTool, callNativeWasmTool } from '@wasm-runtime/nativeWasmTool';
import {
    PDF_SEARCH_WASM_EXPORT_PREFIX,
    PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
    PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
} from '@contracts/searchIndexWire';
import { expect, it } from 'vitest';
import * as v from 'valibot';
import { decodePdfSearchJsonOutput, encodePdfSearchWasmRequest, PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA } from '@contracts/searchIndexWire';
import type { TBrowserSearchWorkerResponse } from '@app/platform/browser-api/browserSearchWorker.types';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { matchPdfSearchPageWindow } from '@pdf-core/matchPdfSearchPageWindow';
import { loadStagedWasmFixture } from '../stagedWasmFixture';
import { installBrowserWasmHostShim } from './browserWasmHostShim';

function fixtureRunner(module: WebAssembly.Module) {
    const tool = instantiateNativeWasmTool(module, { prefix: PDF_SEARCH_WASM_EXPORT_PREFIX, runExport: 'run' });
    if (!tool) {
        throw new Error('Missing search WASM exports');
    }
    return (request: Uint8Array) => {
        const result = callNativeWasmTool(
            tool,
            { label: 'search', maxRequestBytes: PDF_SEARCH_WASM_MAX_REQUEST_BYTES, maxOutputBytes: PDF_SEARCH_WASM_MAX_OUTPUT_BYTES },
            request,
        );
        if (result.status === 'failed') {
            throw Object.assign(new Error(result.error.message), result.error);
        }
        return result.output;
    };
}

const LITERAL_PARITY_VECTORS = [
    ['ascii case', 'The Needle and the needle and NEEDLE.', 'needle'],
    ['astral prefix', '😀 café / 猫 / CAFÉ', 'café'],
    ['nfd text nfc query', 'cafe\u0301 and café', 'café'],
    ['nfc text nfd query', 'café and cafe\u0301', 'cafe\u0301'],
    ['latin ligature in text', 'oﬃce and office and eﬄuent', 'office'],
    ['latin ligature in query', 'office and oﬃce', 'oﬃce'],
    ['german sharp s', 'Straße STRASSE strasse', 'strasse'],
    ['turkish dotted i', 'İstanbul istanbul ISTANBUL ıstanbul', 'istanbul'],
    ['greek marks folded', 'λόγος λογος ΛΟΓΟΣ λόγοσ', 'λογος'],
    ['greek marks written', 'λόγος λογος ΛΟΓΟΣ', 'λόγος'],
    ['greek final sigma', 'σοφός σοφόσ ΣΟΦΟΣ', 'σοφος'],
    ['hebrew niqqud folded', 'שָׁלוֹם שלום שָׁלֹום', 'שלום'],
    ['hebrew niqqud written', 'שָׁלוֹם שלום', 'שָׁלוֹם'],
    ['arabic tashkil folded', 'كِتَابٌ كتاب الكتاب', 'كتاب'],
    ['arabic tatweel', 'كـتـاب كتاب', 'كتاب'],
    ['syriac vowels folded', 'ܫܠܳܡܳܐ ܫܠܡܐ', 'ܫܠܡܐ'],
    ['typographic apostrophe text', "l’homme l'homme L’HOMME", "l'homme"],
    ['typographic apostrophe query', "l’homme l'homme", 'l’homme'],
    ['line break phrase', 'the quick\nbrown fox and the quick brown fox', 'quick brown'],
    ['hyphenated line break', 'a hyphen-\nated word and hyphenated', 'hyphenated'],
    ['soft hyphen', 'co\u00ADoperate cooperate', 'cooperate'],
    ['nbsp', 'foo\u00A0bar foo bar', 'foo bar'],
    ['multiple spaces', 'foo   bar foo\tbar foo bar', 'foo bar'],
    ['zero width joiner', 'foo\u200Dbar foobar', 'foobar'],
    ['zero width space', 'foo\u200Bbar foobar', 'foobar'],
    ['cjk', '東京都 東京 京都', '東京'],
    ['devanagari', 'नमस्ते नमस्\u200Dते', 'नमस्ते'],
    ['combining after astral', '𝒳\u0301 x\u0301 X', 'x'],
    ['whole word punctuation', 'cat, cats; (cat) concat cat_1 cat', 'cat'],
    ['whole word unicode', 'über überall Über', 'über'],
    ['whole word digits', 'v1 v12 1v v1', 'v1'],
    ['regex meta literal', 'a.b a+b (a.b) a*b', 'a.b'],
    ['fullwidth', 'ＡＢＣ abc ABC', 'abc'],
    ['roman numeral compat', 'Ⅳ IV iv', 'iv'],
    ['dz digraph', 'ǆ ǅ Ǆ dž', 'dž'],
    ['overlap', 'aaaa', 'aa'],
    ['empty-ish', '   ', ' '],
    ['dash variants', 'well\u2011known well-known well–known', 'well-known'],
    ['quotes', '“quoted” "quoted"', '"quoted"'],
    ['ellipsis', 'wait… wait...', 'wait...'],
    ['armenian ligature', 'ﬓ մն', 'մն'],
    ['kelvin sign', 'K \u212A k', 'k'],
    ['long s', 'ſeaſon season', 'season'],
] as const satisfies ReadonlyArray<readonly [name: string, text: string, query: string]>;

const LITERAL_PARITY_OPTIONS = [
    { matchCase: false, wholeWord: false, useRegex: false },
    { matchCase: true, wholeWord: false, useRegex: false },
    { matchCase: false, wholeWord: true, useRegex: false },
    { matchCase: true, wholeWord: true, useRegex: false },
] as const;

it('agrees on UTF-16 match offsets and replays a query after the guest refuses a truncated frame', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-search.wasm');
    const run = fixtureRunner(module);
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
        const clean = decodePdfSearchJsonOutput(run(request));
        expect(clean).toEqual(expected);

        const reply = await match({ type: 'matchPageText', payload: { text, query, options, maxMatches } });
        if (!('ok' in reply) || !reply.ok || reply.type !== 'matchPageText') {
            throw new Error(`Unexpected worker reply ${JSON.stringify(reply)}`);
        }
        const { matchingMs, ...browserResult } = reply.data;
        expect(matchingMs).toBeGreaterThanOrEqual(0);
        expect(browserResult).toEqual(clean);

        // The header is intact. Removing the last byte splits the final UTF-8 code point in the guest payload.
        expect(() => run(request.subarray(0, -1))).toThrow(
            expect.objectContaining({ code: 'invalid-request', message: 'Match page payload is not valid UTF-8' }),
        );
        expect(decodePdfSearchJsonOutput(run(request))).toEqual(clean);
    } finally {
        browser.dispose();
    }
});

it('matches identical UTF-16 ranges between TS matchPdfSearchPageWindow and Rust evb-pdf-search matchPage for literal queries', () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-search.wasm');
    const run = fixtureRunner(module);
    const encoder = new TextEncoder();
    const maxMatches = 100;
    for (const [name, text, query] of LITERAL_PARITY_VECTORS) {
        const payload = encoder.encode(text);
        for (const options of LITERAL_PARITY_OPTIONS) {
            const tsMatches = matchPdfSearchPageWindow(text, query, options, maxMatches, 0).matches.map((match) => [
                match.startOffset,
                match.endOffset,
            ]);
            const request = encodePdfSearchWasmRequest({ op: 'matchPage', query, ...options, maxMatches }, payload);
            const rustDecoded = v.parse(PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA, decodePdfSearchJsonOutput(run(request)));
            const rustMatches = rustDecoded.matches.map((match) => [match.startOffset, match.endOffset]);
            expect(tsMatches, `${name} (matchCase=${String(options.matchCase)}, wholeWord=${String(options.wholeWord)})`).toEqual(
                rustMatches,
            );
        }
    }
});
