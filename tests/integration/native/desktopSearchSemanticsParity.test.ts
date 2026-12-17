import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { compileWasmBinary, openDocument } from 'evb-pdf-rs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { encodePdfSearchPagesPayload } from '@contracts/searchIndexWire';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { searchIndexedDocument } from '@electron/features/search/searchIndex';
import { matchPdfSearchPageWindow } from '@pdf-core/matchPdfSearchPageWindow';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');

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

describe('desktop evb-engine search semantic parity', () => {
    let workDir = '';
    let readerModule: WebAssembly.Module;
    let tileModule: WebAssembly.Module;

    beforeAll(async () => {
        workDir = await mkdtemp(join(tmpdir(), 'evb-desktop-search-semantics-'));
        [readerModule, tileModule] = await Promise.all([
            compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
            compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        ]);
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
        if (workDir) {
            await rm(workDir, { recursive: true, force: true });
        }
    });

    it('computes exact UTF-16 match offsets for astral, diacritic, and CJK regex queries and recovers cleanly after an invalid query', async () => {
        const spoolPath = join(workDir, 'astral-regex.pages');
        const text = '😀 café / 猫 / CAFÉ';
        const payload = encodePdfSearchPagesPayload([{ pageNumber: 1, text }]);
        await writeFile(spoolPath, payload);

        const validQuery = {
            query: 'café|猫',
            limit: 10,
            contextChars: 24,
            resultOffset: null,
            matchCase: false,
            wholeWord: false,
            useRegex: true,
            pages: null,
        };

        const first = await runDesktopEngine(
            {
                kind: 'search',
                options: { op: 'pages', revision: 'rev-1', offset: 0, length: payload.byteLength, query: validQuery },
            },
            [spoolPath],
        );
        expect(first.report.op).toBe('matches');
        if (first.report.op !== 'matches') {
            throw new Error(`Unexpected search report: ${first.report.op}`);
        }
        expect(
            first.report.value.results.map(({ pageMatchIndex, startOffset, endOffset, excerpt }) => ({
                pageMatchIndex,
                startOffset,
                endOffset,
                match: excerpt.match,
            })),
        ).toEqual([
            { pageMatchIndex: 0, startOffset: 3, endOffset: 7, match: 'café' },
            { pageMatchIndex: 1, startOffset: 10, endOffset: 11, match: '猫' },
            { pageMatchIndex: 2, startOffset: 14, endOffset: 18, match: 'CAFÉ' },
        ]);
        expect(first.report.value.truncated).toBe(false);

        // An invalid regex error must not poison the warm serve process for subsequent valid queries.
        await expect(
            runDesktopEngine(
                {
                    kind: 'search',
                    options: {
                        op: 'pages',
                        revision: 'rev-1',
                        offset: 0,
                        length: payload.byteLength,
                        query: { ...validQuery, query: '(unterminated' },
                    },
                },
                [spoolPath],
            ),
        ).rejects.toThrow();

        const replayed = await runDesktopEngine(
            {
                kind: 'search',
                options: { op: 'pages', revision: 'rev-1', offset: 0, length: payload.byteLength, query: validQuery },
            },
            [spoolPath],
        );
        expect(replayed.report).toEqual(first.report);
    });

    it('matches identical UTF-16 ranges between TS matchPdfSearchPageWindow and native evb-engine across all 43 Unicode literal vectors', async () => {
        const spoolPath = join(workDir, 'literal-parity.pages');
        const payload = encodePdfSearchPagesPayload(
            LITERAL_PARITY_VECTORS.map(([, text], index) => ({
                pageNumber: index + 1,
                text,
            })),
        );
        await writeFile(spoolPath, payload);

        const maxMatches = 100;
        for (const [index, [name, text, query]] of LITERAL_PARITY_VECTORS.entries()) {
            const pageNumber = index + 1;
            for (const options of LITERAL_PARITY_OPTIONS) {
                const tsMatches = matchPdfSearchPageWindow(text, query, options, maxMatches, 0).matches.map((match) => [
                    match.startOffset,
                    match.endOffset,
                ]);
                const { report } = await runDesktopEngine(
                    {
                        kind: 'search',
                        options: {
                            op: 'pages',
                            revision: 'parity-rev',
                            offset: 0,
                            length: payload.byteLength,
                            query: {
                                query,
                                limit: maxMatches,
                                contextChars: 16,
                                resultOffset: null,
                                ...options,
                                pages: [pageNumber],
                            },
                        },
                    },
                    [spoolPath],
                );
                if (report.op !== 'matches') {
                    throw new Error(`Unexpected search report: ${report.op}`);
                }
                const rustMatches = report.value.results.map((match) => [match.startOffset, match.endOffset]);
                expect(
                    tsMatches,
                    `${name} (matchCase=${String(options.matchCase)}, wholeWord=${String(options.wholeWord)})`,
                ).toEqual(rustMatches);
            }
        }
    });

    it('finds real PDF text matches consistently across desktop evb-engine extraction, D9 viewer WASM text, and external pdftotext', async () => {
        const pdfPath = resolve(REPO_ROOT, 'tests/fixtures/release/packaged-core-smoke.pdf');
        const indexPath = join(workDir, 'smoke.evb-search-index');

        const extracted = await extractPdfDocumentText(pdfPath, {}, { purpose: 'visible-search' });
        expect(extracted.length).toBeGreaterThan(0);

        const readerDoc = await openDocument({
            data: new Uint8Array(readFileSync(pdfPath)),
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        let readerPage1Text = '';
        try {
            expect(readerDoc.numPages).toBe(extracted.length);
            const page1 = await readerDoc.getPage(1);
            readerPage1Text = (await page1.getTextContent()).items
                .map((item) => ('str' in item ? item.str : ''))
                .join(' ');
        } finally {
            await readerDoc.loadingTask.destroy();
        }

        // Pick a real non-trivial token that exists in page 1 text.
        const token = extracted[0]!.text.match(/[A-Za-z]{4,}/u)?.[0];
        expect(token).toBeDefined();
        expect(readerPage1Text.toLowerCase()).toContain(token!.toLowerCase());

        const pdftotextProbe = spawnSync('pdftotext', ['-v'], { stdio: 'ignore' });
        if (pdftotextProbe.error === undefined) {
            const externalText = spawnSync('pdftotext', [pdfPath, '-'], { encoding: 'utf8' });
            expect(externalText.status, externalText.stderr).toBe(0);
            expect(externalText.stdout.toLowerCase()).toContain(token!.toLowerCase());
        }

        const indexed = await searchIndexedDocument(
            {
                indexPath,
                documentRevision: 'smoke-rev-1',
                async *readPages() {
                    for (const page of extracted) {
                        yield page;
                    }
                },
            },
            token!,
            { matchCase: false, wholeWord: true, useRegex: false, limit: 50 },
        );
        expect(indexed.results.length).toBeGreaterThan(0);
        expect(indexed.results[0]!.pageNumber).toBe(1);
        expect(indexed.results[0]!.excerpt.match.toLowerCase()).toBe(token!.toLowerCase());
    });
});
