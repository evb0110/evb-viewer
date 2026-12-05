import {once} from 'node:events';
import {Worker} from 'node:worker_threads';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {WasmJobCollector, wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import type {TPdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerOps';
import {execFileSync} from 'node:child_process';
import {
    mkdtemp,
    readFile,
    readdir,
    rename,
    rm,
    writeFile,
} from 'node:fs/promises';
import {deflateSync, inflateSync} from 'node:zlib';
import {
    degrees,
    PDFDict,
    PDFDocument,
    PDFName,
    PDFRawStream,
    PDFRef,
    PDFString,
    StandardFonts,
} from 'pdf-lib';
import {tmpdir} from 'node:os';
import {
    join,
    resolve,
} from 'node:path';
import {
    afterAll,
    describe,
    expect,
    it,
    vi,
} from 'vitest';
import {
    encodePdfSearchPagesPayload,
    SEARCH_INDEX_TEXT_BUDGET,
    type ISearchIndexCoverage,
    type ISearchIndexResponse,
} from '@contracts/searchIndexWire';
import {
    createPdfSearchWasmRunner,
    loadPdfSearchWasmModule,
} from '@electron/features/search/pdfSearchWasmRunner';
import {executePdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerOps';
import * as pdfSearchWorkerClient from '@electron/features/search/pdfSearchWorkerClient';
import {
    evictPdfSearchWorkerIndexCache,
    runPdfSearchWorkerCommand,
    shutdownPdfSearchWorkers,
} from '@electron/features/search/pdfSearchWorkerClient';
import {
    searchExistingIndex,
    searchIndexedDocument,
    searchPdfPages,
    type IProvisionalSearchMatches,
} from '@electron/features/search/searchIndex';
import {pdfSearchDocument} from '@electron/features/search/main/ipc';
import {readPdfPageTexts, streamPdfPageTexts, streamPdfjsPageTexts} from '@electron/features/search/pdfPageTexts';
import {readDocumentTextSnapshot} from '@electron/features/ocr/main/documentText';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import * as nativeToolCommands from '@electron/native-tools/runNativeToolCommand';
import {readPdfNativePageGeometry} from '@electron/pdf/pdfPageSizes';
import {
    createDocument,
    type IDocumentStore,
    type IPublicationPort,
} from '@document-store/documentDirectory';
import {createNodeStorePort} from '@document-store/nodeStorePort';
import {hasPreservedDocumentTextIdentity} from '@electron/features/documents/main/registerDocumentRevisionInvalidationEffects';
import {
    openDocumentFromFile,
    runWithWorkingCopyReadBacking,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {createEpochMs} from '@contracts/timestamps';
import {
    inspectPdfPageTextVisibility,
    openPdfPageTextVisibilitySession,
} from '@electron/pdf/inspectPdfPageTextVisibility';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import * as workerTasks from '@electron/utils/workerTask';
import {findPdfSearchMatches} from '@pdf-core/pdfSearchAlgorithms';
import {mainJobBroker} from '@electron/resources/jobBroker';

/** Every broker admission slot is free: no native command leases remain active or queued. */
function expectNativeCommandSlotsFree() {
    expect(mainJobBroker.getSnapshot()).toMatchObject({
        active: 0,
        queued: 0,
    });
}

afterAll(() => {
    shutdownPdfSearchWorkers();
});

describe('evb-pdf-search.wasm unified desktop worker', () => {
    it('reports private Search memory and actual index I/O on both terminal reply shapes', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-telemetry-'));
        const indexPath = join(directory, 'private.idx');
        const wasmModule = await loadPdfSearchWasmModule();
        const worker = new Worker(resolve('dist-electron', WORKER_BUNDLES_BY_ID['pdf-search'].fileName), {workerData: {wasmModule}});
        const documentRevision = 'rev-1';
        let id = 0;
        async function run(command: TPdfSearchWorkerCommand) {
            const response = once(worker, 'message');
            worker.postMessage({id: ++id, command});
            const [reply] = await response;
            expect(reply).toHaveProperty('id', id);
            return reply;
        }
        const statCommand = {op: 'stat', indexPath, documentRevision} as const;
        try {
            const error = await run({...statCommand, indexPath: directory});
            expect(error).toMatchObject({
                ok: false, nativeErrorCode: 'io', scope: 'search', generation: 0, peakLinearBytes: 0, retainedLinearBytes: 0,
                telemetry: {phases: {instantiateMs: null, executeMs: expect.any(Number)}},
            });
            const indexed = await run({
                ...statCommand, op: 'index', maxPageTextBytes: 1024, maxTotalTextBytes: 1024,
                pagesBuffer: encodePdfSearchPagesPayload([{pageNumber: 1, text: 'PW02b desktop search'}]),
            });
            const indexBytes = (await readFile(indexPath)).byteLength;
            expect(indexed).toMatchObject({
                ok: true, scope: 'search', generation: 1, peakLinearBytes: expect.any(Number), retainedLinearBytes: expect.any(Number),
                data: {pageCount: 1, pagesWritten: 1},
                telemetry: {
                    phases: {instantiateMs: expect.any(Number), executeMs: expect.any(Number)},
                    io: {hostReadCalls: 0, hostWriteCalls: 1, hostWriteBytes: indexBytes, physicalWriteBytes: indexBytes},
                },
            });
            expect(indexed.peakLinearBytes).toBeGreaterThan(0);
            expect(indexed.retainedLinearBytes).toBe(indexed.peakLinearBytes);
            expect(indexed.data).not.toHaveProperty('scope');
            expect(indexed.data).not.toHaveProperty('telemetry');

            const cached = await run(statCommand);
            expect(cached).toMatchObject({
                ok: true, generation: 1,
                telemetry: {phases: {instantiateMs: null}, io: {hostReadCalls: 0, physicalReadCalls: 0, hostWriteCalls: 0}},
            });
            expect(cached.retainedLinearBytes).toBeGreaterThan(0);
            expect(cached.peakLinearBytes).toBeGreaterThanOrEqual(indexed.retainedLinearBytes);

            worker.postMessage({control: 'evict', indexPath});
            const reloaded = await run(statCommand);
            expect(reloaded).toMatchObject({
                ok: true, generation: 1, data: cached.data,
                telemetry: {io: {hostReadCalls: 1, hostReadBytes: indexBytes, physicalReadBytes: indexBytes, hostWriteCalls: 0}},
            });

            await shutdownPdfSearchWorkers();
            wasmJobTelemetryRing.clear();
            expect(await runPdfSearchWorkerCommand(statCommand)).toEqual(cached.data);
            const [record] = wasmJobTelemetryRing.snapshot();
            expect(record).toMatchObject({
                engine: 'search', host: 'desktop', outcome: 'ok', trap: null,
                phases: {
                    queueMs: expect.any(Number), downloadMs: null, compileReadyMs: expect.any(Number),
                    instantiateMs: expect.any(Number), executeMs: expect.any(Number), releaseMs: expect.any(Number),
                },
                io: {hostReadCalls: 1, hostReadBytes: indexBytes},
            });
            expect(JSON.stringify(record)).not.toContain('private');
        } finally {
            await Promise.all([worker.terminate(), shutdownPdfSearchWorkers()]);
            await rm(directory, {recursive: true, force: true});
        }
    });

    it('keeps the Search request peak on high-water disposal and advances the next binding', async () => {
        const runner = createPdfSearchWasmRunner(await loadPdfSearchWasmModule(), {highWaterBytes: 1});
        const command = {
            op: 'searchPages', documentRevision: 'rev-1', query: 'hit', limit: 5, contextChars: 10,
            matchCase: true, wholeWord: false, useRegex: false,
            pagesBuffer: encodePdfSearchPagesPayload([{pageNumber: 1, text: 'hit'}]),
        } as const;
        for (const generation of [1, 2]) {
            const telemetry = new WasmJobCollector();
            runner.beginRequest(telemetry);
            expect(await executePdfSearchWorkerCommand(runner, command, {telemetry})).toMatchObject({
                results: [{pageNumber: 1}],
            });
            const sample = runner.finishRequest();
            expect(sample).toMatchObject({scope: 'search', generation, retainedLinearBytes: 0});
            expect(sample.peakLinearBytes).toBeGreaterThan(65536);
            expect(telemetry.summary()).toMatchObject({phases: {instantiateMs: expect.any(Number)}, io: {hostReadCalls: 0}});
        }
    });

    it('matches a leading-space literal across blank layout space and multibyte text across a line break', async () => {
        const blank = ' '.repeat(256 * 1024);
        const pages = [
            {
                pageNumber: 1,
                text: `${blank}x needle`,
            },
            {
                pageNumber: 2,
                text: '\u{1D538} naïve café\nrésumé',
            },
        ];
        const search = async (query: string) => await runPdfSearchWorkerCommand({
            op: 'searchPages',
            documentRevision: 'revision',
            query,
            limit: 500,
            contextChars: 8,
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            pagesBuffer: encodePdfSearchPagesPayload(pages),
        }) as ISearchIndexResponse;

        expect((await search(' needle')).results).toEqual([expect.objectContaining({
            pageNumber: 1,
            matchIndex: 0,
            startOffset: blank.length + 1,
            endOffset: blank.length + 8,
            excerpt: expect.objectContaining({match: ' needle'}),
        })]);
        // A space in the query matches the line break; offsets count UTF-16 units.
        expect((await search('café résumé')).results).toEqual([expect.objectContaining({
            pageNumber: 2,
            startOffset: 9,
            endOffset: 20,
            excerpt: expect.objectContaining({match: 'café\nrésumé'}),
        })]);
        expectNativeCommandSlotsFree();
    });

    it('builds an EVBSIDX4 index in memory with no temp input files, supports full query modes, and detects stale revisions', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-pdf-search-wasm-'));
        const indexPath = join(directory, 'doc.evb-search-index');
        try {
            const pagesBuffer = encodePdfSearchPagesPayload([
                {
                    pageNumber: 1,
                    text: 'Café naïve résumé\nneedle Needle',
                },
                {
                    pageNumber: 2,
                    text: 'Whole word: cat caterpillar cat',
                },
            ]);
            const coverage = await runPdfSearchWorkerCommand({
                op: 'index',
                indexPath,
                documentRevision: 'rev-1',
                pageCount: 2,
                maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                pagesBuffer,
            }) as ISearchIndexCoverage;

            expect(coverage).toEqual({
                pageCount: 2,
                pagesScanned: 2,
                pagesWritten: 2,
                truncated: false,
                missingTextPageSample: [],
            });
            // Only the atomic final index file exists — no leftover temp or .input files.
            expect(await readdir(directory)).toEqual(['doc.evb-search-index']);

            const stat = await runPdfSearchWorkerCommand({
                op: 'stat',
                indexPath,
                documentRevision: 'rev-1',
            }) as ISearchIndexCoverage;
            expect(stat).toEqual(coverage);

            const exact = await runPdfSearchWorkerCommand({
                op: 'search',
                indexPath,
                documentRevision: 'rev-1',
                query: 'Needle',
                limit: 50,
                contextChars: 12,
                matchCase: true,
                wholeWord: false,
                useRegex: false,
            }) as ISearchIndexResponse;
            expect(exact.results).toHaveLength(1);
            expect(exact.results[0]).toMatchObject({
                pageNumber: 1,
                excerpt: expect.objectContaining({match: 'Needle'}),
            });

            const wholeWord = await runPdfSearchWorkerCommand({
                op: 'search',
                indexPath,
                documentRevision: 'rev-1',
                query: 'cat',
                limit: 50,
                contextChars: 12,
                matchCase: false,
                wholeWord: true,
                useRegex: false,
            }) as ISearchIndexResponse;
            expect(wholeWord.results).toHaveLength(2);
            expect(wholeWord.results.map(hit => hit.pageNumber)).toEqual([
                2,
                2,
            ]);

            const regexUnicodeNormalized = await runPdfSearchWorkerCommand({
                op: 'search',
                indexPath,
                documentRevision: 'rev-1',
                query: 'cafe\u0301\\s+nai\u0308ve',
                limit: 50,
                contextChars: 12,
                matchCase: false,
                wholeWord: false,
                useRegex: true,
            }) as ISearchIndexResponse;
            expect(regexUnicodeNormalized.results).toHaveLength(1);
            expect(regexUnicodeNormalized.results[0]).toMatchObject({
                pageNumber: 1,
                excerpt: expect.objectContaining({match: 'Café naïve'}),
            });

            const stale = await runPdfSearchWorkerCommand({
                op: 'stat',
                indexPath,
                documentRevision: 'rev-2',
            });
            expect(stale).toEqual({stale: true});
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('cancels an aborted search without wedging the warm worker pool', async () => {
        const controller = new AbortController();
        const cancelReason = new Error('Search canceled');
        controller.abort(cancelReason);

        await expect(runPdfSearchWorkerCommand({
            op: 'searchPages',
            documentRevision: 'revision',
            query: 'needle',
            limit: 500,
            contextChars: 8,
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            pagesBuffer: encodePdfSearchPagesPayload([{
                pageNumber: 1,
                text: 'a needle',
            }]),
        }, controller.signal)).rejects.toBe(cancelReason);

        const followUp = await runPdfSearchWorkerCommand({
            op: 'searchPages',
            documentRevision: 'revision',
            query: 'needle',
            limit: 500,
            contextChars: 8,
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            pagesBuffer: encodePdfSearchPagesPayload([{
                pageNumber: 1,
                text: 'a needle',
            }]),
        }) as ISearchIndexResponse;
        expect(followUp.results).toHaveLength(1);
        expectNativeCommandSlotsFree();
    });

    it('refuses a truncated binary page record and keeps the warm worker reusable', async () => {
        const encoded = encodePdfSearchPagesPayload([{
            pageNumber: 1,
            text: 'a needle',
        }]);
        await expect(runPdfSearchWorkerCommand({
            op: 'searchPages',
            documentRevision: 'revision',
            query: 'needle',
            limit: 500,
            contextChars: 8,
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            pagesBuffer: encoded.subarray(0, Math.floor(encoded.byteLength / 2)),
        })).rejects.toThrow(/Invalid search index input page/u);

        const recovered = await runPdfSearchWorkerCommand({
            op: 'searchPages',
            documentRevision: 'revision',
            query: 'needle',
            limit: 500,
            contextChars: 8,
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            pagesBuffer: encoded,
        }) as ISearchIndexResponse;
        expect(recovered.results).toHaveLength(1);
        expectNativeCommandSlotsFree();
    });

    it('reclaims WASM linear memory after crossing its high-water bound and keeps serving queries', async () => {
        const wasmModule = await loadPdfSearchWasmModule();
        // Set a small 2 MiB high-water threshold so a single large index request triggers instance recycling.
        const runner = createPdfSearchWasmRunner(wasmModule, {highWaterBytes: 2 * 1024 * 1024});
        const directory = await mkdtemp(join(tmpdir(), 'evb-pdf-search-highwater-'));
        const indexPath = join(directory, 'large.evb-search-index');
        try {
            const largeText = `${'alpha beta gamma delta '.repeat(60_000)}unique-marker`;
            const coverage = await executePdfSearchWorkerCommand(runner, {
                op: 'index',
                indexPath,
                documentRevision: 'large-rev',
                pageCount: 1,
                maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                pagesBuffer: encodePdfSearchPagesPayload([{
                    pageNumber: 1,
                    text: largeText,
                }]),
            }) as ISearchIndexCoverage;
            expect(coverage.pagesWritten).toBe(1);
            // Instance was reclaimed immediately after the large call exceeded highWaterBytes.
            expect(runner.memoryBytes()).toBe(0);

            const found = await executePdfSearchWorkerCommand(runner, {
                op: 'search',
                indexPath,
                documentRevision: 'large-rev',
                query: 'unique-marker',
                limit: 10,
                contextChars: 12,
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            }) as ISearchIndexResponse;
            expect(found.results).toHaveLength(1);
            expect(found.results[0]?.excerpt.match).toBe('unique-marker');
        } finally {
            runner.dispose();
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });
});

describe('native PDF search integration', () => {
    it.each([
        'failure',
        'abort',
    ] as const)('discards a staged worker batch and propagates failure or cancellation without publishing partial pages: %s', async (outcome) => {
        const pdfPath = resolve('tests/fixtures/electron/semtext/search.pdf');
        const baselinePages = [];
        for await (const page of streamPdfPageTexts(pdfPath, {visiblePageOnly: true})) {baselinePages.push(page);}
        expect(baselinePages).toHaveLength(2);
        const matches = baselinePages.flatMap(page => findPdfSearchMatches(page.text, '123 עולם abc')
            .map(match => ({
                pageNumber: page.pageNumber,
                text: page.text.slice(match.startOffset, match.endOffset),
            })));
        expect(matches).toEqual([
            {pageNumber: 1, text: '123 עולם abc'},
            {pageNumber: 2, text: '123 עולם abc'},
        ]);

        const worker = vi.spyOn(workerTasks, 'runResultWorkerTask');
        const controller = new AbortController();
        const reason = new Error('Reader canceled the search');
        const failure = new Error('PDF.js worker failed mid-batch');
        const yielded: number[] = [];
        const readSearchPages = async (signal?: AbortSignal) => {
            for await (const page of streamPdfPageTexts(pdfPath, {
                visiblePageOnly: true,
                signal,
            })) {
                yielded.push(page.pageNumber);
            }
        };
        try {
            // The first page arrives before the worker fails or aborts on the second.
            // Because batches are staged until validated, page 1 is never published.
            worker.mockImplementation(async (options) => {
                options.onProgressMessage?.({
                    type: 'page',
                    page: {
                        pageNumber: 1,
                        text: 'incomplete staged batch',
                    },
                });
                if (outcome === 'abort') {
                    controller.abort(reason);
                    throw reason;
                }
                throw failure;
            });
            if (outcome === 'abort') {
                await expect(readSearchPages(controller.signal)).rejects.toBe(reason);
            } else {
                await expect(readSearchPages()).rejects.toBe(failure);
            }
            expect(yielded).toEqual([]);
            expect(worker).toHaveBeenCalled();
            expectNativeCommandSlotsFree();
        } finally {
            worker.mockRestore();
        }
    }, 20_000);

    it('reads bounded OCR visibility windows through a single-open WASM session matching one-shot inspection', async () => {
        const pdfPath = resolve('tests/fixtures/electron/semtext/search.pdf');
        const pdfPageOpsBinary = resolveNativePageOpsPath() ?? undefined;
        expect(pdfPageOpsBinary).toBeTruthy();
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-visibility-session-'));
        try {
            const oneShot = await inspectPdfPageTextVisibility({
                pdfPath,
                pageNumbers: [
                    1,
                    2,
                ],
                pdfPageOpsBinary,
                tempDir,
                withEvbOcrText: true,
            });
            expect(oneShot.status).toBe('available');

            const session = openPdfPageTextVisibilitySession({
                pdfPath,
                pdfPageOpsBinary,
                tempDir,
                withEvbOcrText: true,
                reuseSession: true,
            });
            try {
                const win1 = await session.inspectPages([1]);
                const win2 = await session.inspectPages([2]);
                expect(win1.status).toBe('available');
                expect(win2.status).toBe('available');
                expect(win1.visibility.get(1)).toEqual(oneShot.visibility.get(1));
                expect(win2.visibility.get(2)).toEqual(oneShot.visibility.get(2));
            } finally {
                await session.close();
            }

            // Replacing the file at the same path with a DIFFERENT PDF of the exact same
            // byte length must evict the cached descriptor-bound index instead of reusing it.
            const makeTwoPagePdf = async (drawTextOnPage2: boolean, titlePadding: number) => {
                const doc = await PDFDocument.create();
                doc.setTitle('p'.repeat(titlePadding));
                doc.addPage([
                    200,
                    200,
                ]);
                const page2 = doc.addPage([
                    200,
                    200,
                ]);
                if (drawTextOnPage2) {
                    const font = await doc.embedFont(StandardFonts.Helvetica);
                    page2.drawText('Visible text on page two', {
                        x: 20,
                        y: 100,
                        size: 12,
                        font,
                    });
                }
                return Buffer.from(await doc.save({useObjectStreams: false}));
            };
            const rawWithText = await makeTwoPagePdf(true, 10);
            const rawBlank = await makeTwoPagePdf(false, 10);
            const padToLength = (buf: Uint8Array, targetLen: number): Uint8Array => {
                const diff = targetLen - buf.byteLength;
                if (diff <= 0) {return buf;}
                return Buffer.concat([
                    buf,
                    Buffer.from(diff === 1 ? '\n' : `\n%${' '.repeat(diff - 2)}`),
                ]);
            };
            const maxLen = Math.max(rawWithText.byteLength, rawBlank.byteLength);
            const pdfWithText = padToLength(rawWithText, maxLen);
            const pdfBlank = padToLength(rawBlank, maxLen);
            expect(pdfBlank.byteLength).toBe(pdfWithText.byteLength);

            const targetPath = join(tempDir, 'swapped.pdf');
            await writeFile(targetPath, pdfWithText);
            const swapSession = openPdfPageTextVisibilitySession({
                pdfPath: targetPath,
                pdfPageOpsBinary,
                tempDir,
                withEvbOcrText: true,
                reuseSession: true,
            });
            try {
                const beforeSwap = await swapSession.inspectPages([2]);
                expect(beforeSwap.status).toBe('available');
                expect(beforeSwap.visibility.get(2)?.paintedText).toBe(true);

                // Replace the file at the same path with a different PDF of identical length.
                await rm(targetPath);
                await writeFile(targetPath, pdfBlank);

                const afterSwap = await swapSession.inspectPages([2]);
                expect(afterSwap.status).toBe('available');
                expect(afterSwap.visibility.get(2)?.paintedText).toBe(false);
            } finally {
                await swapSession.close();
            }
            expectNativeCommandSlotsFree();
        } finally {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('scans provisional desktop search pages incrementally without re-scanning earlier chunks and preserves global ordinals', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-provisional-inc-'));
        const indexPath = join(tempDir, 'provisional.evb-search-index');
        const scannedPageNumbersPerCall: number[][] = [];
        const decodePageNumbers = (buf: Uint8Array) => {
            const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
            const pages: number[] = [];
            let offset = 0;
            while (offset + 12 <= buf.byteLength) {
                const pageNumber = view.getUint32(offset, true);
                const textLen = view.getUint32(offset + 8, true);
                pages.push(pageNumber);
                offset += 12 + textLen;
            }
            return pages;
        };
        const originalRunPdfSearchWorkerCommand = pdfSearchWorkerClient.runPdfSearchWorkerCommand;
        const workerSpy = vi.spyOn(pdfSearchWorkerClient, 'runPdfSearchWorkerCommand').mockImplementation((command, signal, options) => {
            if (command.op === 'searchPages') {
                scannedPageNumbersPerCall.push(decodePageNumbers(command.pagesBuffer));
            }
            return originalRunPdfSearchWorkerCommand(command, signal, options);
        });
        try {
            const pageGates = [
                Promise.withResolvers<void>(),
                Promise.withResolvers<void>(),
                Promise.withResolvers<void>(),
                Promise.withResolvers<void>(),
            ];
            const provisionalUpdates: IProvisionalSearchMatches[] = [];
            const searchPromise = searchIndexedDocument(
                {
                    indexPath,
                    documentRevision: 'rev-inc-1',
                    async *readPages(_signal, _pageCount, onProgress) {
                        const texts = ['alpha needle', 'beta needle', 'gamma needle', 'delta needle'];
                        for (let i = 0; i < texts.length; i += 1) {
                            await pageGates[i]!.promise;
                            onProgress(i + 1);
                            yield {pageNumber: i + 1, text: texts[i]!};
                        }
                    },
                },
                'needle',
                {matchCase: false, wholeWord: false, useRegex: false, limit: 2},
                {
                    onProvisionalMatches(matches) {
                        provisionalUpdates.push(matches);
                    },
                },
            );

            // Release page 1 -> provisional scan scans page 1 only (1 match).
            pageGates[0]!.resolve();
            await vi.waitFor(() => expect(provisionalUpdates).toHaveLength(1));
            expect(provisionalUpdates[0]).toMatchObject({
                truncated: false,
                results: [expect.objectContaining({pageNumber: 1, matchIndex: 0})],
            });

            // Release page 2 -> provisional scan scans page 2 only (reaches limit=2, not yet truncated).
            pageGates[1]!.resolve();
            await vi.waitFor(() => expect(provisionalUpdates).toHaveLength(2));
            expect(provisionalUpdates[1]).toMatchObject({
                truncated: false,
                results: [
                    expect.objectContaining({pageNumber: 1, matchIndex: 0}),
                    expect.objectContaining({pageNumber: 2, matchIndex: 1}),
                ],
            });

            // Release page 3 -> provisional scan probes page 3 only and discovers overflow -> truncated: true!
            pageGates[2]!.resolve();
            await vi.waitFor(() => expect(provisionalUpdates).toHaveLength(3));
            expect(provisionalUpdates[2]).toMatchObject({
                truncated: true,
                results: [
                    expect.objectContaining({pageNumber: 1, matchIndex: 0}),
                    expect.objectContaining({pageNumber: 2, matchIndex: 1}),
                ],
            });

            // Release page 4 -> provisional search already finished, so page 4 is NEVER provisionally scanned.
            pageGates[3]!.resolve();
            const finalResponse = await searchPromise;
            expect(finalResponse.truncated).toBe(true);
            expect(finalResponse.results.map((hit) => ({page: hit.pageNumber, index: hit.matchIndex}))).toEqual([
                {page: 1, index: 0},
                {page: 2, index: 1},
            ]);

            // Every provisional searchPages call received strictly disjoint, incremental page chunks.
            expect(scannedPageNumbersPerCall).toEqual([[1], [2], [3]]);
        } finally {
            workerSpy.mockRestore();
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('drains the remaining unscanned provisional delta while the final index write is still running', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-provisional-tail-'));
        const indexPath = join(tempDir, 'provisional-tail.evb-search-index');
        const originalRun = pdfSearchWorkerClient.runPdfSearchWorkerCommand;
        const firstProvisionalGate = Promise.withResolvers<void>();
        const indexGate = Promise.withResolvers<void>();
        let searchPagesCalls = 0;
        let indexStarted = false;
        const workerSpy = vi.spyOn(pdfSearchWorkerClient, 'runPdfSearchWorkerCommand').mockImplementation(async (command, signal, options) => {
            if (command.op === 'searchPages') {
                searchPagesCalls += 1;
                if (searchPagesCalls === 1) {
                    await firstProvisionalGate.promise;
                }
            } else if (command.op === 'index') {
                indexStarted = true;
                await indexGate.promise;
            }
            return originalRun(command, signal, options);
        });
        try {
            const provisionalUpdates: IProvisionalSearchMatches[] = [];
            const searchPromise = searchIndexedDocument(
                {
                    indexPath,
                    documentRevision: 'rev-tail-1',
                    async *readPages(_signal, _pageCount, onProgress) {
                        onProgress(1);
                        yield {pageNumber: 1, text: 'first needle'};
                        onProgress(2);
                        yield {pageNumber: 2, text: 'second needle'};
                    },
                },
                'needle',
                {matchCase: false, wholeWord: false, useRegex: false, limit: 10},
                {
                    onProvisionalMatches(matches) {
                        provisionalUpdates.push(matches);
                    },
                },
            );

            // Wait until extraction finished and the final `index` command started while the first provisional call is still held.
            await vi.waitFor(() => expect(indexStarted).toBe(true));
            expect(searchPagesCalls).toBe(1);

            // Release the held provisional call while `index` is STILL blocked: the follower must still drain page 2!
            firstProvisionalGate.resolve();
            await vi.waitFor(() => expect(provisionalUpdates.at(-1)?.results).toHaveLength(2));
            expect(provisionalUpdates.at(-1)?.results.map((hit) => hit.pageNumber)).toEqual([1, 2]);

            indexGate.resolve();
            const finalResponse = await searchPromise;
            expect(finalResponse.results).toHaveLength(2);
        } finally {
            firstProvisionalGate.resolve();
            indexGate.resolve();
            workerSpy.mockRestore();
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('proves before/after extracted-text byte equality for metadata, outline, and non-text annotations while invalidating rotation and text edits', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-text-lineage-proof-'));
        try {
            const createBasePdf = async () => {
                const doc = await PDFDocument.create();
                const font = await doc.embedFont(StandardFonts.Helvetica);
                const p1 = doc.addPage([400, 260]);
                // Non-square page with CropBox [0, 0, 200, 260] and hidden text at x=250 so CropBox & rotation geometry matter.
                p1.setCropBox(0, 0, 200, 260);
                p1.drawText('VisibleAlpha', {x: 20, y: 180, size: 14, font});
                p1.drawText('CroppedHidden', {x: 250, y: 180, size: 14, font});
                const p2 = doc.addPage([400, 260]);
                p2.drawText('SecondPageBeta', {x: 20, y: 180, size: 14, font});
                return doc;
            };

            const extractUtf8Bytes = async (pdfPath: string) => {
                const pages: Array<{pageNumber: number; text: string}> = [];
                for await (const page of streamPdfPageTexts(pdfPath, {visiblePageOnly: true})) {
                    pages.push({pageNumber: page.pageNumber, text: page.text});
                }
                return Buffer.from(JSON.stringify(pages), 'utf8');
            };

            const readPageOneGeometry = async (pdfPath: string) => {
                const oraclePdfinfo = resolveExternalPdfOracle('pdfinfo');
                const {stdout} = await runNativeToolCommand(oraclePdfinfo, ['-box', '-f', '1', '-l', '1', pdfPath], {
                    commandLabel: 'pdfinfo(lineage geometry)',
                });
                const sizeMatch = /^Page\s+1\s+size:\s+(\d+(?:\.\d+)?)\s+x\s+(\d+(?:\.\d+)?)/mu.exec(stdout);
                const rotMatch = /^Page\s+1\s+rot:\s+(-?\d+)$/mu.exec(stdout);
                const width = Number(sizeMatch?.[1] ?? Number.NaN);
                const height = Number(sizeMatch?.[2] ?? Number.NaN);
                const rot = (((Number(rotMatch?.[1] ?? Number.NaN) % 360) + 360) % 360);
                const quarterTurn = rot === 90 || rot === 270;
                return {
                    rot,
                    renderedWidth: quarterTurn ? height : width,
                    renderedHeight: quarterTurn ? width : height,
                };
            };

            const basePdfPath = join(tempDir, 'base.pdf');
            const baseDoc = await createBasePdf();
            await writeFile(basePdfPath, await baseDoc.save());
            const baseExtracted = await extractUtf8Bytes(basePdfPath);
            const baseGeometry = await readPageOneGeometry(basePdfPath);
            expect(baseExtracted.toString('utf8')).toContain('VisibleAlpha');
            expect(baseExtracted.toString('utf8')).not.toContain('CroppedHidden');
            expect(baseGeometry).toEqual({rot: 0, renderedWidth: 200, renderedHeight: 260});

            // 1. Metadata-only edit: extracted UTF-8 bytes and page geometry are 100% identical.
            const metaDoc = await PDFDocument.load(await (await createBasePdf()).save());
            metaDoc.setTitle('Updated Document Title');
            metaDoc.setAuthor('Lineage Proof Author');
            metaDoc.setSubject('Metadata only');
            const metaPdfPath = join(tempDir, 'meta.pdf');
            await writeFile(metaPdfPath, await metaDoc.save());
            expect((await extractUtf8Bytes(metaPdfPath)).equals(baseExtracted)).toBe(true);
            expect(await readPageOneGeometry(metaPdfPath)).toEqual(baseGeometry);

            // 2. Bookmark/outline-only edit: extracted UTF-8 bytes and page geometry are 100% identical.
            const outlineDoc = await PDFDocument.load(await (await createBasePdf()).save());
            const outlineItemRef = outlineDoc.context.nextRef();
            const outlinesRef = outlineDoc.context.nextRef();
            outlineDoc.context.assign(
                outlineItemRef,
                outlineDoc.context.obj({
                    Title: PDFString.of('Chapter 1'),
                    Parent: outlinesRef,
                    Dest: [outlineDoc.getPage(0).ref, PDFName.of('Fit')],
                }),
            );
            outlineDoc.context.assign(
                outlinesRef,
                outlineDoc.context.obj({
                    Type: PDFName.of('Outlines'),
                    First: outlineItemRef,
                    Last: outlineItemRef,
                    Count: 1,
                }),
            );
            outlineDoc.catalog.set(PDFName.of('Outlines'), outlinesRef);
            const outlinePdfPath = join(tempDir, 'outline.pdf');
            await writeFile(outlinePdfPath, await outlineDoc.save());
            expect((await extractUtf8Bytes(outlinePdfPath)).equals(baseExtracted)).toBe(true);
            expect(await readPageOneGeometry(outlinePdfPath)).toEqual(baseGeometry);

            // 3. Pure non-text annotation write (Highlight + Sticky Note /Text): extracted UTF-8 bytes and geometry are 100% identical.
            const annotDoc = await PDFDocument.load(await (await createBasePdf()).save());
            const highlightRef = annotDoc.context.register(
                annotDoc.context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Highlight'),
                    Rect: [18, 175, 120, 198],
                    QuadPoints: [18, 198, 120, 198, 18, 175, 120, 175],
                    C: [1, 1, 0],
                }),
            );
            const stickyNoteRef = annotDoc.context.register(
                annotDoc.context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Text'),
                    Rect: [140, 175, 164, 199],
                    Contents: PDFString.of('Sticky note comment'),
                }),
            );
            annotDoc.getPage(0).node.set(PDFName.of('Annots'), annotDoc.context.obj([highlightRef, stickyNoteRef]));
            const annotPdfPath = join(tempDir, 'annot.pdf');
            await writeFile(annotPdfPath, await annotDoc.save());
            expect((await extractUtf8Bytes(annotPdfPath)).equals(baseExtracted)).toBe(true);
            expect(await readPageOneGeometry(annotPdfPath)).toEqual(baseGeometry);

            // 4. Page rotation changes page rotation and rendered MediaBox/CropBox geometry (pdfPageTexts.ts:69): MUST NOT be exempted!
            const rotatedDoc = await PDFDocument.load(await (await createBasePdf()).save());
            rotatedDoc.getPage(0).setRotation(degrees(90));
            const rotatedPdfPath = join(tempDir, 'rotated.pdf');
            await writeFile(rotatedPdfPath, await rotatedDoc.save());
            const rotatedGeometry = await readPageOneGeometry(rotatedPdfPath);
            expect(rotatedGeometry).not.toEqual(baseGeometry);
            expect(rotatedGeometry).toEqual({rot: 90, renderedWidth: 260, renderedHeight: 200});

            // 5. Text-modifying edit (page delete) changes extracted text.
            const deletedDoc = await PDFDocument.load(await (await createBasePdf()).save());
            deletedDoc.removePage(1);
            const deletedPdfPath = join(tempDir, 'deleted.pdf');
            await writeFile(deletedPdfPath, await deletedDoc.save());
            expect((await extractUtf8Bytes(deletedPdfPath)).equals(baseExtracted)).toBe(false);

            // Wire DocumentDirectory + searchIndexedDocument + hasPreservedDocumentTextIdentity end to end:
            await setDocumentStoreRootForTests(join(tempDir, 'store'));
            try {
                const entry = await openDocumentFromFile(basePdfPath, {});
                const indexPath = join(tempDir, 'lineage.evb-search-index');
                const readPagesSpy = vi.fn(async function* (pages: Array<{pageNumber: number; text: string}>) {
                    for (const p of pages) {
                        yield p;
                    }
                });

                const ti1 = entry.doc.state().textIdentity!;
                expect(ti1).toMatch(/^ti1:/u);

                // Cold search on rev 1 builds the index once.
                const first = await searchIndexedDocument(
                    {
                        indexPath,
                        documentRevision: entry.session.token(),
                        textIdentity: ti1,
                        readPages: () => readPagesSpy([{pageNumber: 1, text: 'VisibleAlpha'}]),
                    },
                    'VisibleAlpha',
                    {matchCase: false, wholeWord: false, useRegex: false},
                );
                expect(first.results).toHaveLength(1);
                expect(readPagesSpy).toHaveBeenCalledTimes(1);

                // Retain rev 1 & rev 2 for undo/redo tests.
                await entry.doc.retain([1, 2, 3]);

                // Non-text edit (e.g. metadata/bookmark/highlight) inherits textIdentity -> cache HIT + invalidation skipped!
                const prevTok1 = entry.session.token();
                await entry.doc.mutate(null, {
                    kind: 'rewrite',
                    source: metaPdfPath,
                    drafts: 'clear',
                    textIdentity: 'inherit',
                });
                const tok2 = entry.session.token();
                expect(entry.doc.state().textIdentity).toBe(ti1);
                expect(
                    hasPreservedDocumentTextIdentity({
                        version: 1,
                        documentRef: requireDocumentRef(entry.ref),
                        authority: 'electron-working-copy',
                        token: requireDocumentRevisionToken(tok2),
                        previousToken: requireDocumentRevisionToken(prevTok1),
                        contentRevision: 2,
                        mintedAt: createEpochMs(),
                        reason: 'native-mutation',
                    }),
                ).toBe(true);
                const second = await searchIndexedDocument(
                    {
                        indexPath,
                        documentRevision: tok2,
                        textIdentity: entry.doc.state().textIdentity,
                        readPages: () => readPagesSpy([{pageNumber: 1, text: 'SHOULD_NOT_REINDEX'}]),
                    },
                    'VisibleAlpha',
                    {matchCase: false, wholeWord: false, useRegex: false},
                );
                expect(second.results).toHaveLength(1);
                expect(readPagesSpy).toHaveBeenCalledTimes(1);

                // Text-modifying edit (default refresh) -> invalidates cache and triggers rebuild!
                await entry.doc.mutate(2, {
                    kind: 'rewrite',
                    source: deletedPdfPath,
                    drafts: 'clear',
                });
                const tok3 = entry.session.token();
                const ti3 = entry.doc.state().textIdentity!;
                expect(ti3).not.toBe(ti1);
                // Older retained revision file (`r2.pdf`) must NOT inherit current revision 3's textIdentity.
                const staleRevisionPath = join(entry.ref, '..', 'r2.pdf');
                expect(pdfSearchDocument(staleRevisionPath, requireDocumentRevisionToken(tok3)).textIdentity).toBeUndefined();
                // Current revision file (`r3.pdf`) carries revision 3's exact textIdentity.
                const currentRevisionPath = join(entry.ref, '..', entry.doc.state().current!.file);
                expect(pdfSearchDocument(currentRevisionPath, requireDocumentRevisionToken(tok3)).textIdentity).toBe(ti3);
                expect(
                    hasPreservedDocumentTextIdentity({
                        version: 1,
                        documentRef: requireDocumentRef(entry.ref),
                        authority: 'electron-working-copy',
                        token: requireDocumentRevisionToken(tok3),
                        previousToken: requireDocumentRevisionToken(tok2),
                        contentRevision: 3,
                        mintedAt: createEpochMs(),
                        reason: 'page-ops',
                    }),
                ).toBe(false);
                const third = await searchIndexedDocument(
                    {
                        indexPath,
                        documentRevision: tok3,
                        textIdentity: ti3,
                        readPages: () => readPagesSpy([{pageNumber: 1, text: 'UpdatedAfterDelete'}]),
                    },
                    'UpdatedAfterDelete',
                    {matchCase: false, wholeWord: false, useRegex: false},
                );
                expect(third.results).toHaveLength(1);
                expect(readPagesSpy).toHaveBeenCalledTimes(2);

                // Undo from rev 3 -> rev 2 restores ti1 (different from ti3 so invalidates rev 3's index and rebuilds for ti1).
                await entry.doc.restore(3, 2);
                expect(entry.doc.state().textIdentity).toBe(ti1);
                expect(
                    hasPreservedDocumentTextIdentity({
                        version: 1,
                        documentRef: requireDocumentRef(entry.ref),
                        authority: 'electron-working-copy',
                        token: requireDocumentRevisionToken(entry.session.token()),
                        previousToken: requireDocumentRevisionToken(tok3),
                        contentRevision: 2,
                        mintedAt: createEpochMs(),
                        reason: 'write',
                    }),
                ).toBe(false);

                // Undo from rev 2 -> rev 1 preserves ti1 across both revisions!
                const tok2BeforeUndo = entry.session.token();
                await entry.doc.restore(2, 1);
                expect(entry.doc.state().textIdentity).toBe(ti1);
                expect(
                    hasPreservedDocumentTextIdentity({
                        version: 1,
                        documentRef: requireDocumentRef(entry.ref),
                        authority: 'electron-working-copy',
                        token: requireDocumentRevisionToken(entry.session.token()),
                        previousToken: requireDocumentRevisionToken(tok2BeforeUndo),
                        contentRevision: 1,
                        mintedAt: createEpochMs(),
                        reason: 'write',
                    }),
                ).toBe(true);

                // Legacy fallback: when textIdentity is null, searchIndexedDocument keys cleanly on documentRevision.
                const legacyDoc = await createDocument(
                    {
                        port: createNodeStorePort(join(tempDir, 'legacy-store')),
                        publication: {
                            witness: async () => 'w1',
                            source: async () => basePdfPath,
                            publish: async () => ({status: 'published', witness: 'w1'}),
                        } satisfies IPublicationPort,
                    } satisfies IDocumentStore,
                    {ext: 'pdf', destination: basePdfPath},
                );
                await legacyDoc.close();
                const legacyRev1 = await searchIndexedDocument(
                    {
                        indexPath: join(tempDir, 'legacy.evb-search-index'),
                        documentRevision: '1',
                        textIdentity: null,
                        readPages: () => readPagesSpy([{pageNumber: 1, text: 'LegacyOne'}]),
                    },
                    'LegacyOne',
                    {matchCase: false, wholeWord: false, useRegex: false},
                );
                expect(legacyRev1.results).toHaveLength(1);
                const callsBeforeLegacyRev2 = readPagesSpy.mock.calls.length;
                const legacyRev2 = await searchIndexedDocument(
                    {
                        indexPath: join(tempDir, 'legacy.evb-search-index'),
                        documentRevision: '2',
                        textIdentity: null,
                        readPages: () => readPagesSpy([{pageNumber: 1, text: 'LegacyTwo'}]),
                    },
                    'LegacyTwo',
                    {matchCase: false, wholeWord: false, useRegex: false},
                );
                expect(legacyRev2.results).toHaveLength(1);
                expect(readPagesSpy).toHaveBeenCalledTimes(callsBeforeLegacyRev2 + 1);
            } finally {
                await setDocumentStoreRootForTests(null);
            }
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('matches pdfinfo -box visible-page text across inherited/fractional/offset boxes, quarter turns, Real /Rotate overrides, edge words, and page-scoped assistant reads', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-w05-search-boxes-'));
        try {
            const {readPdfPageTexts, streamPdfPageTexts} = await import('@electron/features/search/pdfPageTexts');

            // Build a multi-page PDF covering:
            // P1: Offset MediaBox [-30 -20 370 280], fractional CropBox [10.25 15.75 210.5 185.25], Rotate 0
            // P2: Inherited MediaBox [0 0 400 260] and inherited CropBox [40 30 220 200], Rotate 90
            // P3: MediaBox [0 0 400 260], CropBox [40 30 220 200], Rotate 180
            // P4: MediaBox [0 0 400 260], CropBox [40 30 220 200], Rotate 270
            // P5: MediaBox [0 0 400 260], CropBox [40 30 220 200], Real /Rotate 90.0 (Poppler effective rot = 0!)
            // P6: Parent int /Rotate 90, leaf Real /Rotate 0.0 (Poppler effective rot = 90!)
            const pageSpecs = [
                {
                    label: 'offset-fractional-rot0',
                    media: '[-30 -20 370 280]',
                    crop: '[10.25 15.75 210.5 185.25]',
                    parentRot: null as string | null,
                    rot: null as string | null,
                    inheritBoxes: false,
                    stream: [
                        'BT /F1 12 Tf 20 100 Td (IN_P1_CENTER) Tj ET',
                        'BT /F1 10 Tf 12 20 Td (IN_P1_EDGE) Tj ET',
                        'BT /F1 12 Tf 260 100 Td (OUT_P1_RIGHT) Tj ET',
                        'BT /F1 12 Tf -20 100 Td (OUT_P1_LEFT) Tj ET',
                    ].join('\n'),
                },
                {
                    label: 'inherited-crop-rot90',
                    media: null,
                    crop: null,
                    parentRot: null,
                    rot: '90',
                    inheritBoxes: true,
                    stream: 'BT /F1 12 Tf 60 100 Td (IN_P2_ROT90) Tj ET\nBT /F1 12 Tf 280 100 Td (OUT_P2_ROT90) Tj ET',
                },
                {
                    label: 'rot180',
                    media: '[0 0 400 260]',
                    crop: '[40 30 220 200]',
                    parentRot: null,
                    rot: '180',
                    inheritBoxes: false,
                    stream: 'BT /F1 12 Tf 60 100 Td (IN_P3_ROT180) Tj ET\nBT /F1 12 Tf 280 100 Td (OUT_P3_ROT180) Tj ET',
                },
                {
                    label: 'rot270',
                    media: '[0 0 400 260]',
                    crop: '[40 30 220 200]',
                    parentRot: null,
                    rot: '270',
                    inheritBoxes: false,
                    stream: 'BT /F1 12 Tf 60 100 Td (IN_P4_ROT270) Tj ET\nBT /F1 12 Tf 280 100 Td (OUT_P4_ROT270) Tj ET',
                },
                {
                    label: 'real-rot-90-poppler-0',
                    media: '[0 0 400 260]',
                    crop: '[40 30 220 200]',
                    parentRot: null,
                    rot: '90.0',
                    inheritBoxes: false,
                    stream: 'BT /F1 12 Tf 60 100 Td (IN_P5_REAL90) Tj ET\nBT /F1 12 Tf 280 100 Td (OUT_P5_REAL90) Tj ET',
                },
                {
                    label: 'real-rot-0-over-int-90-poppler-90',
                    media: '[0 0 400 260]',
                    crop: '[40 30 220 200]',
                    parentRot: '90',
                    rot: '0.0',
                    inheritBoxes: false,
                    stream: 'BT /F1 12 Tf 60 100 Td (IN_P6_REAL0) Tj ET\nBT /F1 12 Tf 280 100 Td (OUT_P6_REAL0) Tj ET',
                },
            ];

            const objs: Array<string | null> = [null, null]; // 1=Catalog, 2=Root Pages
            const addObj = (body: string | null) => {
                objs.push(body);
                return objs.length;
            };
            const fontId = addObj('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>');
            const topKids: string[] = [];
            for (const spec of pageSpecs) {
                const parentId = addObj(null);
                const contentId = addObj(`<< /Length ${Buffer.byteLength(spec.stream)} >>\nstream\n${spec.stream}\nendstream`);
                const pageDict = [
                    '<< /Type /Page',
                    `/Parent ${parentId} 0 R`,
                    ...(spec.media ? [`/MediaBox ${spec.media}`] : []),
                    ...(spec.crop ? [`/CropBox ${spec.crop}`] : []),
                    ...(spec.rot ? [`/Rotate ${spec.rot}`] : []),
                    `/Resources << /Font << /F1 ${fontId} 0 R >> >>`,
                    `/Contents ${contentId} 0 R`,
                    '>>',
                ].join(' ');
                const pageId = addObj(pageDict);
                objs[parentId - 1] = [
                    '<< /Type /Pages',
                    '/Parent 2 0 R',
                    `/Kids [${pageId} 0 R]`,
                    '/Count 1',
                    ...(spec.inheritBoxes ? ['/MediaBox [0 0 400 260]', '/CropBox [40 30 220 200]'] : []),
                    ...(spec.parentRot ? [`/Rotate ${spec.parentRot}`] : []),
                    '>>',
                ].join(' ');
                topKids.push(`${parentId} 0 R`);
            }
            objs[0] = '<< /Type /Catalog /Pages 2 0 R >>';
            objs[1] = `<< /Type /Pages /Kids [${topKids.join(' ')}] /Count ${pageSpecs.length} >>`;

            const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
            let offset = chunks[0]!.length;
            const offsets: number[] = [0];
            for (let i = 0; i < objs.length; i += 1) {
                offsets.push(offset);
                const entry = Buffer.from(`${i + 1} 0 obj\n${objs[i]!}\nendobj\n`, 'ascii');
                chunks.push(entry);
                offset += entry.length;
            }
            const xrefOffset = offset;
            chunks.push(Buffer.from(`xref\n0 ${objs.length + 1}\n0000000000 65535 f \n`, 'ascii'));
            for (const objOffset of offsets.slice(1)) {
                chunks.push(Buffer.from(`${String(objOffset).padStart(10, '0')} 00000 n \n`, 'ascii'));
            }
            chunks.push(Buffer.from(`trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`, 'ascii'));

            const pdfPath = join(tempDir, 'w05-search-boxes.pdf');
            await writeFile(pdfPath, Buffer.concat(chunks));

            // 1. Full visible-page search stream (normal search index path).
            const streamedPages: Array<{pageNumber: number; text: string}> = [];
            for await (const page of streamPdfPageTexts(pdfPath, {visiblePageOnly: true})) {
                streamedPages.push({pageNumber: page.pageNumber, text: page.text});
            }
            expect(streamedPages).toHaveLength(6);
            expect(streamedPages[0]!.text).toContain('IN_P1_CENTER');
            expect(streamedPages[0]!.text).toContain('IN_P1_EDGE');
            expect(streamedPages[0]!.text).not.toContain('OUT_P1_RIGHT');
            expect(streamedPages[0]!.text).not.toContain('OUT_P1_LEFT');
            expect(streamedPages[1]!.text).toContain('IN_P2_ROT90');
            expect(streamedPages[1]!.text).not.toContain('OUT_P2_ROT90');
            expect(streamedPages[2]!.text).toContain('IN_P3_ROT180');
            expect(streamedPages[2]!.text).not.toContain('OUT_P3_ROT180');
            expect(streamedPages[3]!.text).toContain('IN_P4_ROT270');
            expect(streamedPages[3]!.text).not.toContain('OUT_P4_ROT270');
            expect(streamedPages[4]!.text).toContain('IN_P5_REAL90');
            expect(streamedPages[4]!.text).not.toContain('OUT_P5_REAL90');
            expect(streamedPages[5]!.text).toContain('IN_P6_REAL0');
            expect(streamedPages[5]!.text).not.toContain('OUT_P6_REAL0');

            // 2. Page-scoped assistant search path (`readPdfPageTexts` with `visiblePageOnly: true`, non-contiguous subset).
            const assistantPages = await readPdfPageTexts(pdfPath, [2, 5, 6], undefined, {visiblePageOnly: true});
            expect(assistantPages.map((p) => p.pageNumber)).toEqual([2, 5, 6]);
            expect(assistantPages[0]!.text).toBe(streamedPages[1]!.text);
            expect(assistantPages[1]!.text).toBe(streamedPages[4]!.text);
            expect(assistantPages[2]!.text).toBe(streamedPages[5]!.text);

            // 3. Compare byte-identical output against baseline `pdfinfo -box` + `pdftotext -x -y -W -H` oracle!
            const oraclePdfinfo = resolveExternalPdfOracle('pdfinfo');
            const oraclePdftotext = resolveExternalPdfOracle('pdftotext');
            const {stdout: boxOut} = await runNativeToolCommand(oraclePdfinfo, ['-box', '-f', '1', '-l', '6', pdfPath], {
                commandLabel: 'pdfinfo(w05-search-oracle)',
            });
            const boxRe = /^Page\s+(\d+)\s+(MediaBox|CropBox):\s+(\S+)\s+(\S+)\s+(\S+)\s+(\S+)\s*$/gmu;
            const rotRe = /^Page\s+(\d+)\s+rot:\s+(-?\d+)\s*$/gmu;
            const medias = new Map<number, number[]>();
            const crops = new Map<number, number[]>();
            for (const [, p, kind, ...vals] of boxOut.matchAll(boxRe)) {
                (kind === 'CropBox' ? crops : medias).set(Number(p), vals.map(Number));
            }
            for (const [, p, r] of boxOut.matchAll(rotRe)) {
                const pageNum = Number(p);
                const [mx0 = 0, my0 = 0, mx1 = 0, my1 = 0] = medias.get(pageNum)!;
                const [x0 = 0, y0 = 0, x1 = 0, y1 = 0] = crops.get(pageNum)!;
                const rot = ((Number(r) % 360) + 360) % 360;
                const [x, y, w, h] =
                    rot === 90
                        ? [y0 - my0, x0 - mx0, y1 - y0, x1 - x0]
                        : rot === 180
                          ? [mx1 - x1, y0 - my0, x1 - x0, y1 - y0]
                          : rot === 270
                            ? [my1 - y1, mx1 - x1, y1 - y0, x1 - x0]
                            : [x0 - mx0, my1 - y1, x1 - x0, y1 - y0];
                const {stdout: oracleText} = await runNativeToolCommand(
                    oraclePdftotext,
                    [
                        '-x',
                        String(Math.round(x)),
                        '-y',
                        String(Math.round(y)),
                        '-W',
                        String(Math.max(1, Math.round(w))),
                        '-H',
                        String(Math.max(1, Math.round(h))),
                        '-f',
                        String(pageNum),
                        '-l',
                        String(pageNum),
                        pdfPath,
                        '-',
                    ],
                    {commandLabel: 'pdftotext(w05-search-oracle)'},
                );
                const expectedTokens = oracleText.replace(/\f$/u, '').trim().split(/\s+/u).filter(Boolean).sort();
                const actualTokens = streamedPages[pageNum - 1]!.text.trim().split(/\s+/u).filter(Boolean).sort();
                expect(actualTokens).toEqual(expectedTokens);
            }
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('falls back to crop-aware PDF.js instead of unclipped pdftotext when Wasm geometry fails on a corrupt startxref (S1)', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-w05-s1-corrupt-startxref-'));
        try {
            const doc = await PDFDocument.create();
            const font = await doc.embedFont(StandardFonts.Helvetica);
            const page = doc.addPage([400, 200]);
            page.setCropBox(0, 0, 180, 200);
            page.drawText('VISIBLE_INSIDE_CROP', {x: 20, y: 120, size: 12, font});
            page.drawText('HIDDEN_OUTSIDE_CROP', {x: 240, y: 120, size: 12, font});
            const validBytes = Buffer.from(await doc.save({useObjectStreams: false}));
            const validText = validBytes.toString('latin1');
            const corruptText = validText.replace(/startxref\r?\n\d+/u, 'startxref\n999999');
            expect(corruptText).not.toBe(validText);

            const pdfPath = join(tempDir, 'cropped-corrupt-startxref.pdf');
            await writeFile(pdfPath, Buffer.from(corruptText, 'latin1'));

            // Confirm Wasm page-sizes geometry actually fails on this corrupt startxref.
            const pdfPageOpsBinary = resolveNativePageOpsPath();
            expect(pdfPageOpsBinary).toBeTruthy();
            await expect(
                readPdfNativePageGeometry(pdfPath, {
                    pdfPageOpsBinary: pdfPageOpsBinary!,
                    tempDir,
                }),
            ).rejects.toThrow();

            // Search stream with visiblePageOnly must NOT fall back to unclipped pdftotext.
            const streamed: Array<{pageNumber: number; text: string}> = [];
            for await (const item of streamPdfPageTexts(pdfPath, {visiblePageOnly: true})) {
                streamed.push({pageNumber: item.pageNumber, text: item.text});
            }
            expect(streamed).toHaveLength(1);
            expect(streamed[0]!.text).toContain('VISIBLE_INSIDE_CROP');
            expect(streamed[0]!.text).not.toContain('HIDDEN_OUTSIDE_CROP');

            // Page-scoped assistant query path must also clip out HIDDEN text.
            const scoped = await readPdfPageTexts(pdfPath, [1], undefined, {visiblePageOnly: true});
            expect(scoped).toHaveLength(1);
            expect(scoped[0]!.text).toContain('VISIBLE_INSIDE_CROP');
            expect(scoped[0]!.text).not.toContain('HIDDEN_OUTSIDE_CROP');
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('invalidates legacy text-6/text-7/text-8 disk indexes, rebuilds and reuses text-9, and enforces D15 float CropBox ∩ MediaBox clipping (S2)', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-p207-s2-text9-crop-edges-'));
        try {
            // Build a 2-page PDF covering both S2 crop-edge cases (D15):
            // P1: MediaBox [0 0 300 200], CropBox [0 0 100.499 200] -> float CropBox ∩ MediaBox keeps X at x=100.1, excludes OUTSIDE_100.
            // P2: MediaBox [0 0 300 200], CropBox [25 0 340 200] -> effective x=25..300 keeps clipped T + VISIBLE_275, excludes complete LEFT.
            const makePdfWithStreams = () => {
                const p1Stream =
                    'BT /F1 10 Tf 10 100 Td (INSIDE_100) Tj ET\nBT /F1 1 Tf 100.1 80 Td (X) Tj ET\nBT /F1 10 Tf 150 100 Td (OUTSIDE_100) Tj ET';
                const p2Stream = 'BT /F1 10 Tf 2 100 Td (LEFT) Tj ET\nBT /F1 10 Tf 60 100 Td (VISIBLE_275) Tj ET';
                const objs = [
                    '<< /Type /Catalog /Pages 2 0 R >>',
                    '<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>',
                    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
                    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /CropBox [0 0 100.499 200] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>',
                    `<< /Length ${Buffer.byteLength(p1Stream)} >>\nstream\n${p1Stream}\nendstream`,
                    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /CropBox [25 0 340 200] /Resources << /Font << /F1 3 0 R >> >> /Contents 7 0 R >>',
                    `<< /Length ${Buffer.byteLength(p2Stream)} >>\nstream\n${p2Stream}\nendstream`,
                ];
                const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
                let offset = chunks[0]!.length;
                const offsets: number[] = [0];
                for (let i = 0; i < objs.length; i += 1) {
                    offsets.push(offset);
                    const entry = Buffer.from(`${i + 1} 0 obj\n${objs[i]!}\nendobj\n`, 'ascii');
                    chunks.push(entry);
                    offset += entry.length;
                }
                const xrefOffset = offset;
                chunks.push(Buffer.from(`xref\n0 ${objs.length + 1}\n0000000000 65535 f \n`, 'ascii'));
                for (const objOffset of offsets.slice(1)) {
                    chunks.push(Buffer.from(`${String(objOffset).padStart(10, '0')} 00000 n \n`, 'ascii'));
                }
                chunks.push(Buffer.from(`trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`, 'ascii'));
                return Buffer.concat(chunks);
            };

            const pdfPath = join(tempDir, 'crop-edge-cases.pdf');
            await writeFile(pdfPath, makePdfWithStreams());

            // 1. Verify exact D15 literal visible-search outputs (float CropBox ∩ MediaBox).
            const extracted: Array<{pageNumber: number; text: string}> = [];
            for await (const page of streamPdfPageTexts(pdfPath, {visiblePageOnly: true})) {
                extracted.push({pageNumber: page.pageNumber, text: page.text});
            }
            expect(extracted).toEqual([
                {pageNumber: 1, text: 'INSIDE_100\nX'},
                {pageNumber: 2, text: 'T VISIBLE_275'},
            ]);
            expect(extracted[0]!.text).not.toContain('OUTSIDE_100');
            expect(extracted[1]!.text).not.toContain('LEFT');

            // Legacy Poppler integer-box observation (separately labeled comparison, NOT product truth per D15):
            // Poppler's integer `-W 100` rounds CropBox 100.499 down and omits `X` at x=100.1; page 2 matches `VISIBLE_275`.
            const oraclePdftotext = resolveExternalPdfOracle('pdftotext');
            const {stdout: legacyPopplerP1} = await runNativeToolCommand(
                oraclePdftotext,
                ['-x', '0', '-y', '0', '-W', '100', '-H', '200', '-f', '1', '-l', '1', pdfPath, '-'],
                {commandLabel: 'pdftotext(s2-legacy-comparison-p1)'},
            );
            const {stdout: legacyPopplerP2} = await runNativeToolCommand(
                oraclePdftotext,
                ['-x', '25', '-y', '0', '-W', '275', '-H', '200', '-f', '2', '-l', '2', pdfPath, '-'],
                {commandLabel: 'pdftotext(s2-legacy-comparison-p2)'},
            );
            expect(legacyPopplerP1.replace(/\s+/gu, ' ').trim()).toBe('INSIDE_100');
            expect(legacyPopplerP2.replace(/\s+/gu, ' ').trim()).toContain('VISIBLE_275');
            expect(legacyPopplerP2).not.toContain('LEFT');

            // 2. Seed on-disk text-6, text-7, and text-8 indexes for this unchanged PDF (both rev: and ti: identity keys)
            //    and prove stale miss via searchExistingIndex -> bounded direct search -> rebuild under text-9 -> reopen & reuse!
            for (const variant of [
                {label: 'rev-v6', documentRevision: 'unchanged-rev-1', textIdentity: null, legacyKey: 'text-6:rev:unchanged-rev-1'},
                {label: 'ti-v6', documentRevision: 'unchanged-rev-2', textIdentity: 'ti1:abc123', legacyKey: 'text-6:ti:ti1:abc123'},
                {label: 'rev-v7', documentRevision: 'unchanged-rev-3', textIdentity: null, legacyKey: 'text-7:rev:unchanged-rev-3'},
                {label: 'ti-v7', documentRevision: 'unchanged-rev-4', textIdentity: 'ti1:def456', legacyKey: 'text-7:ti:ti1:def456'},
                {label: 'rev-v8', documentRevision: 'unchanged-rev-5', textIdentity: null, legacyKey: 'text-8:rev:unchanged-rev-5'},
                {label: 'ti-v8', documentRevision: 'unchanged-rev-6', textIdentity: 'ti1:ghi789', legacyKey: 'text-8:ti:ti1:ghi789'},
            ] as const) {
                const indexPath = join(tempDir, `legacy-${variant.label}.evb-search-index`);
                await runPdfSearchWorkerCommand({
                    op: 'index',
                    indexPath,
                    documentRevision: variant.legacyKey,
                    pageCount: 2,
                    maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                    maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                    pagesBuffer: encodePdfSearchPagesPayload([
                        {pageNumber: 1, text: 'INSIDE_100 STALE_LEGACY_EDGE'},
                        {pageNumber: 2, text: 'LEFT VISIBLE_275'},
                    ]),
                });

                let readCalls = 0;
                const indexedDoc = {
                    indexPath,
                    documentRevision: variant.documentRevision,
                    textIdentity: variant.textIdentity,
                    readPages(signal: AbortSignal, _pageCount: number | undefined, onProgress: (pageNumber: number) => void) {
                        readCalls += 1;
                        return streamPdfPageTexts(pdfPath, {signal, visiblePageOnly: true}, onProgress);
                    },
                };

                // Existing text-6/text-7/text-8 index must be reported stale (cache miss) on upgrade.
                const staleMiss = await searchExistingIndex(indexedDoc, 'STALE_LEGACY_EDGE', {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                });
                expect(staleMiss).toBeNull();
                expect(readCalls).toBe(0);

                // Bounded direct search (assistant page-scoped fallback on cache miss) reads only requested pages without building index.
                const boundedDirectPages = await readPdfPageTexts(pdfPath, [2], undefined, {visiblePageOnly: true});
                const boundedDirect = await searchPdfPages(indexedDoc, boundedDirectPages, 'VISIBLE_275', {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                    pages: [2],
                });
                expect(boundedDirect.results).toHaveLength(1);
                expect(boundedDirect.results[0]!.pageNumber).toBe(2);
                expect(readCalls).toBe(0);

                // Searching rebuilds under text-9 from float CropBox ∩ MediaBox: LEFT & STALE_LEGACY_EDGE excluded, X & VISIBLE_275 found.
                const rebuiltLeft = await searchIndexedDocument(indexedDoc, 'LEFT', {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                });
                expect(rebuiltLeft.results).toEqual([]);
                expect(readCalls).toBe(1);

                // Evict in-worker cache to simulate reopen, then verify persisted text-9 disk index is reused without rebuilding.
                evictPdfSearchWorkerIndexCache(indexPath);
                const reused = await searchExistingIndex(indexedDoc, 'X', {
                    matchCase: true,
                    wholeWord: false,
                    useRegex: false,
                });
                expect(reused).not.toBeNull();
                expect(reused!.results).toHaveLength(1);
                expect(reused!.results[0]!.pageNumber).toBe(1);
                expect(readCalls).toBe(1);
            }
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('keeps 24 independently embedded TrueType fonts under 400 MiB peak RSS across worker chunks (P2-07 memory regression)', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-p207-book24-'));
        try {
            // Reconstruct the multi-font GlyphLessFont stress book directly from foreign-rtl.pdf.
            const sourcePdf = await PDFDocument.load(await readFile(resolve('tests/fixtures/browser/search/foreign-rtl.pdf')));
            const p1Node = sourcePdf.getPage(0).node;
            const resources = p1Node.lookup(PDFName.of('Resources'), PDFDict);
            const fontsDict = resources.lookup(PDFName.of('Font'), PDFDict);
            const fontKey = fontsDict.keys()[0]!;
            const type0Font = fontsDict.lookup(fontKey, PDFDict);
            const requireRawStream = (value: unknown, label: string): PDFRawStream => {
                if (!(value instanceof PDFRawStream)) {
                    throw new Error(`Expected PDFRawStream for ${label}`);
                }
                return value;
            };
            const toUnicodeStream = requireRawStream(type0Font.lookup(PDFName.of('ToUnicode')), 'ToUnicode');
            const descendants = type0Font.lookup(PDFName.of('DescendantFonts'));
            const cidFontRef = (descendants as unknown as {get(idx: number): PDFRef}).get(0);
            const cidFont = sourcePdf.context.lookup(cidFontRef, PDFDict);
            const cidToGidStream = requireRawStream(cidFont.lookup(PDFName.of('CIDToGIDMap')), 'CIDToGIDMap');
            const descriptor = cidFont.lookup(PDFName.of('FontDescriptor'), PDFDict);
            const fontFileStream = requireRawStream(descriptor.lookup(PDFName.of('FontFile2')), 'FontFile2');
            const inflateStream = (stream: PDFRawStream) => {
                const filter = stream.dict.get(PDFName.of('Filter'));
                return filter?.toString() === '/FlateDecode' ? inflateSync(stream.contents) : Buffer.from(stream.contents);
            };
            const contentsObj = p1Node.lookup(PDFName.of('Contents'));
            const contentParts: Buffer[] = [];
            if (contentsObj instanceof PDFRawStream) {
                contentParts.push(inflateStream(contentsObj));
            } else if (contentsObj && typeof (contentsObj as unknown as {size?: () => number}).size === 'function') {
                const arr = contentsObj as unknown as {size(): number; get(i: number): PDFRef};
                for (let idx = 0; idx < arr.size(); idx += 1) {
                    contentParts.push(inflateStream(requireRawStream(sourcePdf.context.lookup(arr.get(idx)), `Contents[${idx}]`)));
                }
            }
            const ttfBytes = inflateStream(fontFileStream);
            const cidToGidBytes = inflateStream(cidToGidStream);
            const toUnicodeBytes = inflateStream(toUnicodeStream);
            const contentBytes = Buffer.from(Buffer.concat(contentParts).toString('latin1').replace(/\/Im1\s+Do/gu, ''), 'latin1');

            const ttfDeflated = deflateSync(ttfBytes);
            const gidDeflated = deflateSync(cidToGidBytes);
            const ucDeflated = deflateSync(toUnicodeBytes);
            const contentDeflated = deflateSync(contentBytes);

            const objs: Buffer[] = [Buffer.alloc(0), Buffer.alloc(0)];
            const addObj = (body: Buffer | string) => {
                objs.push(typeof body === 'string' ? Buffer.from(body, 'ascii') : body);
                return objs.length;
            };
            const addStream = (compressed: Buffer, extraDict = '') =>
                addObj(
                    Buffer.concat([
                        Buffer.from(`<< /Length ${compressed.byteLength} /Filter /FlateDecode ${extraDict} >>\nstream\n`, 'ascii'),
                        compressed,
                        Buffer.from('\nendstream', 'ascii'),
                    ]),
                );

            const pageRefs: number[] = [];
            for (let i = 0; i < 24; i += 1) {
                const fId = addStream(ttfDeflated, `/Length1 ${ttfBytes.byteLength}`);
                const mId = addStream(gidDeflated);
                const uId = addStream(ucDeflated);
                const descId = addObj(
                    `<< /Type /FontDescriptor /FontName /GlyphLessFont /FontFile2 ${fId} 0 R /Ascent 1000 /Descent -1 /CapHeight 1000 /FontBBox [0 0 500 1000] /Flags 5 /ItalicAngle 0 /StemV 80 >>`,
                );
                const cidId = addObj(
                    `<< /Type /Font /BaseFont /GlyphLessFont /Subtype /CIDFontType2 /CIDSystemInfo << /Ordering (Identity) /Registry (Adobe) /Supplement 0 >> /DW 500 /FontDescriptor ${descId} 0 R /CIDToGIDMap ${mId} 0 R >>`,
                );
                const fontId = addObj(
                    `<< /Type /Font /BaseFont /GlyphLessFont /Subtype /Type0 /Encoding /Identity-H /ToUnicode ${uId} 0 R /DescendantFonts [${cidId} 0 R] >>`,
                );
                const cId = addStream(contentDeflated);
                pageRefs.push(
                    addObj(
                        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1800 720] /Resources << /Font << ${fontKey.toString()} ${fontId} 0 R >> >> /Contents ${cId} 0 R >>`,
                    ),
                );
            }
            objs[0] = Buffer.from('<< /Type /Catalog /Pages 2 0 R >>', 'ascii');
            objs[1] = Buffer.from(`<< /Type /Pages /Count ${pageRefs.length} /Kids [${pageRefs.map((id) => `${id} 0 R`).join(' ')}] >>`, 'ascii');

            const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
            let offset = chunks[0]!.byteLength;
            const offsets: number[] = [0];
            for (let i = 0; i < objs.length; i += 1) {
                offsets.push(offset);
                const entry = Buffer.concat([Buffer.from(`${i + 1} 0 obj\n`, 'ascii'), objs[i]!, Buffer.from('\nendobj\n', 'ascii')]);
                chunks.push(entry);
                offset += entry.byteLength;
            }
            const xrefOffset = offset;
            chunks.push(Buffer.from(`xref\n0 ${objs.length + 1}\n0000000000 65535 f \n`, 'ascii'));
            for (const objOffset of offsets.slice(1)) {
                chunks.push(Buffer.from(`${String(objOffset).padStart(10, '0')} 00000 n \n`, 'ascii'));
            }
            chunks.push(Buffer.from(`trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`, 'ascii'));
            const bookPath = join(tempDir, 'book24.pdf');
            await writeFile(bookPath, Buffer.concat(chunks));

            const childScriptPath = join(tempDir, 'run-book24.mjs');
            await writeFile(
                childScriptPath,
                `
import {Worker} from 'node:worker_threads';
import {pathToFileURL} from 'node:url';
const [workerPath, pdfPath] = process.argv.slice(2);
let count = 0;
let firstText = '';
for (let a = 1; a <= 24; a += 12) {
    const b = Math.min(24, a + 11);
    let ok = false;
    await new Promise((resolvePromise, rejectPromise) => {
        const worker = new Worker(pathToFileURL(workerPath), {
            workerData: {pdfPath, firstPage: a, lastPage: b, purpose: 'catalog'},
            resourceLimits: {maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8},
        });
        worker.on('message', (msg) => {
            if (msg.type === 'page') {
                if (msg.page.pageNumber !== count + 1 || msg.page.overBudget) {
                    rejectPromise(new Error('Invalid page emission'));
                    return;
                }
                if (count === 0) firstText = msg.page.text;
                count += 1;
            } else {
                if (!msg.ok) rejectPromise(new Error(msg.error));
                else ok = true;
            }
        });
        worker.on('error', rejectPromise);
        worker.on('exit', (code) => {
            if (code !== 0 || !ok || count !== b) rejectPromise(new Error('Worker exited ' + code));
            else resolvePromise();
        });
    });
}
console.log(JSON.stringify({count, firstText, peakMiB: process.resourceUsage().maxRSS / 1024}));
`,
                'utf8',
            );

            const stdout = execFileSync(process.execPath, [childScriptPath, resolve('dist-electron/pdf-text-worker.js'), bookPath], {
                encoding: 'utf8',
                timeout: 120_000,
            }).trim();
            const result = JSON.parse(stdout) as {count: number; firstText: string; peakMiB: number};
            expect(result.count).toBe(24);
            expect(result.firstText).toContain('السلام عليكم');
            expect(result.peakMiB).toBeLessThan(400);
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    async function createFortyPageMarkerPdf(tempDir: string, fileName = 'forty-pages.pdf', prefix = 'PAGE_MARKER') {
        const doc = await PDFDocument.create();
        const font = await doc.embedFont(StandardFonts.Helvetica);
        for (let i = 1; i <= 40; i += 1) {
            const page = doc.addPage([300, 200]);
            page.drawText(`${prefix}_${String(i).padStart(2, '0')} body text`, {x: 20, y: 120, size: 12, font});
        }
        const pdfPath = join(tempDir, fileName);
        await writeFile(pdfPath, await doc.save());
        return pdfPath;
    }

    it('handles sparse ranges, batch cap continuation, and single-page caps with zero pdftotext launches', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-p207-sparse-caps-'));
        const pdftotextCalls: string[] = [];
        const originalRunNativeToolCommand = nativeToolCommands.runNativeToolCommand;
        const spawnSpy = vi.spyOn(nativeToolCommands, 'runNativeToolCommand').mockImplementation((command, args, options) => {
            if (/pdftotext(\.exe)?$/iu.test(command)) {
                pdftotextCalls.push(command);
            }
            return originalRunNativeToolCommand(command, args, options);
        });
        try {
            const plainPdfPath = await createFortyPageMarkerPdf(tempDir);

            // 1. Sparse ranges (unsorted + duplicate + >32 pages across 2 workers).
            const sparseList = [39, 1, 5, 1, ...Array.from({length: 34}, (_, i) => i + 2)];
            const sparsePages = await readPdfPageTexts(plainPdfPath, sparseList);
            const expectedSparse = Array.from(new Set(sparseList)).sort((a, b) => a - b);
            expect(sparsePages.map((p) => p.pageNumber)).toEqual(expectedSparse);
            expect(sparsePages[0]!.text).toContain('PAGE_MARKER_01');
            expect(sparsePages.at(-1)!.text).toContain('PAGE_MARKER_39');

            // 2. Batch cap + continuation without false overBudget markers.
            const continued: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
            for await (const page of streamPdfjsPageTexts(plainPdfPath, {firstPage: 1, lastPage: 5}, undefined, {
                purpose: 'catalog',
                maxPageBytes: 4096,
                maxBatchBytes: 35,
            })) {
                continued.push(page);
            }
            expect(continued.map((p) => p.pageNumber)).toEqual([1, 2, 3, 4, 5]);
            expect(continued.every((p) => p.overBudget === undefined)).toBe(true);

            // 3. Single-page cap stops cleanly with overBudget: true.
            const capped: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
            for await (const page of streamPdfPageTexts(plainPdfPath, {firstPage: 1, lastPage: 5, maxPageBytes: 4})) {
                capped.push(page);
            }
            expect(capped).toEqual([{pageNumber: 1, text: '', overBudget: true}]);
            expect(pdftotextCalls).toEqual([]);
            expectNativeCommandSlotsFree();
        } finally {
            spawnSpy.mockRestore();
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('handles mid-page cancel and multi-batch source replacement cleanly', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-p207-cancel-replace-'));
        try {
            const plainPdfPath = await createFortyPageMarkerPdf(tempDir);

            // 4. True mid-page cancel: abort from the real worker's first page-progress frame while mid-batch.
            const cancelController = new AbortController();
            const cancelReason = new Error('Canceled mid-page stream');
            const seenBeforeCancel: number[] = [];
            let abortedMidBatch = false;
            let workerExited = false;
            let workerExitedAtAbort = true;
            let brokerActiveAtAbort = 0;
            const originalRunResultWorkerTask = workerTasks.runResultWorkerTask;
            const cancelWorkerSpy = vi
                .spyOn(workerTasks, 'runResultWorkerTask')
                .mockImplementation(((options: Parameters<typeof workerTasks.runResultWorkerTask>[0]) => {
                    const taskPromise = originalRunResultWorkerTask({
                        ...options,
                        onProgressMessage(payload: unknown) {
                            const handled = options.onProgressMessage?.(payload) ?? false;
                            if (
                                handled &&
                                !abortedMidBatch &&
                                typeof payload === 'object' &&
                                payload !== null &&
                                (payload as {type?: unknown}).type === 'page'
                            ) {
                                abortedMidBatch = true;
                                workerExitedAtAbort = workerExited;
                                brokerActiveAtAbort = mainJobBroker.getSnapshot().active;
                                cancelController.abort(cancelReason);
                            }
                            return handled;
                        },
                    } as never);
                    return taskPromise.finally(() => {
                        workerExited = true;
                    });
                }) as typeof workerTasks.runResultWorkerTask);
            try {
                await expect(
                    (async () => {
                        for await (const page of streamPdfPageTexts(plainPdfPath, {signal: cancelController.signal})) {
                            seenBeforeCancel.push(page.pageNumber);
                        }
                    })(),
                ).rejects.toBe(cancelReason);
            } finally {
                cancelWorkerSpy.mockRestore();
            }
            expect(abortedMidBatch).toBe(true);
            expect(workerExitedAtAbort).toBe(false);
            expect(brokerActiveAtAbort).toBeGreaterThanOrEqual(1);
            expect(workerExited).toBe(true);
            expect(seenBeforeCancel).toEqual([]);
            expectNativeCommandSlotsFree();

            // 4b. Multi-batch visibility window (40 pages): replacing the PDF during worker batch 2 yields 0 pages.
            const replaceablePdfPath = join(tempDir, 'forty-replaceable.pdf');
            await writeFile(replaceablePdfPath, await readFile(plainPdfPath));
            const replacementPdfPath = await createFortyPageMarkerPdf(tempDir, 'forty-replacement.pdf', 'REPLACEMENT_MARKER');
            let batchIndex = 0;
            let replacedDuringBatchTwo = false;
            const replaceWorkerSpy = vi
                .spyOn(workerTasks, 'runResultWorkerTask')
                .mockImplementation(((options: Parameters<typeof workerTasks.runResultWorkerTask>[0]) => {
                    const currentBatch = batchIndex;
                    batchIndex += 1;
                    const taskPromise = originalRunResultWorkerTask(options as never);
                    if (currentBatch === 1) {
                        return taskPromise.then(async (result) => {
                            await rename(replacementPdfPath, replaceablePdfPath);
                            replacedDuringBatchTwo = true;
                            return result;
                        });
                    }
                    return taskPromise;
                }) as typeof workerTasks.runResultWorkerTask);
            const yieldedDuringReplace: number[] = [];
            try {
                await expect(
                    (async () => {
                        for await (const page of streamPdfPageTexts(replaceablePdfPath)) {
                            yieldedDuringReplace.push(page.pageNumber);
                        }
                    })(),
                ).rejects.toThrow('PDF source changed during text extraction');
            } finally {
                replaceWorkerSpy.mockRestore();
            }
            expect(replacedDuringBatchTwo).toBe(true);
            expect(yieldedDuringReplace).toEqual([]);
            expectNativeCommandSlotsFree();
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('handles encrypted empty password, unreadable corrupt xref, catalog snapshot, and indexed search with zero pdftotext launches', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-p207-enc-corrupt-'));
        const pdftotextCalls: string[] = [];
        const originalRunNativeToolCommand = nativeToolCommands.runNativeToolCommand;
        const spawnSpy = vi.spyOn(nativeToolCommands, 'runNativeToolCommand').mockImplementation((command, args, options) => {
            if (/pdftotext(\.exe)?$/iu.test(command)) {
                pdftotextCalls.push(command);
            }
            return originalRunNativeToolCommand(command, args, options);
        });
        try {
            const plainPdfPath = await createFortyPageMarkerPdf(tempDir);

            // 5. Encrypted PDF with empty user password extracts cleanly.
            const encryptedPdfPath = join(tempDir, 'encrypted-empty-user-pass.pdf');
            await runDesktopQpdfWasm({command: 'fixture-encrypt', userPassword: '', ownerPassword: 'owner-secret', revision: 6, inputPath: plainPdfPath, outputPath: encryptedPdfPath});
            const encryptedPages = await readPdfPageTexts(encryptedPdfPath, [1, 40]);
            expect(encryptedPages.map((p) => p.pageNumber)).toEqual([1, 40]);
            expect(encryptedPages[0]!.text).toContain('PAGE_MARKER_01');
            expect(encryptedPages[1]!.text).toContain('PAGE_MARKER_40');

            // 6. Unreadable corrupt xref fails extraction cleanly (never turns into empty text).
            const brokenPdfPath = join(tempDir, 'corrupt-unreadable.pdf');
            await writeFile(brokenPdfPath, Buffer.from('%PDF-1.7\n1 0 obj\n<< /Broken\nxref\n999999 1\nstartxref\n999999\n%%EOF\n', 'ascii'));
            await expect(readPdfPageTexts(brokenPdfPath, [1])).rejects.toThrow();

            // 7. Catalog snapshot & persistent search index invoke pdftotext 0 times.
            await setDocumentStoreRootForTests(join(tempDir, 'store'));
            try {
                const opened = await openDocumentFromFile(plainPdfPath, {});
                const snapshot = await runWithWorkingCopyReadBacking(opened.ref, (physicalPath) =>
                    readDocumentTextSnapshot(opened.ref, physicalPath, requireDocumentRevisionToken(opened.session.token()), 2),
                );
                expect(snapshot.pages).toHaveLength(2);
            } finally {
                await setDocumentStoreRootForTests(null);
            }
            const idxPath = join(tempDir, 'zero-pdftotext.evb-search-index');
            const searched = await searchIndexedDocument(
                {
                    indexPath: idxPath,
                    documentRevision: 'rev-zero-pdftotext',
                    readPages: (signal, pageCount, onProgress) =>
                        streamPdfPageTexts(plainPdfPath, {signal, visiblePageOnly: true, lastPage: pageCount ?? 2}, onProgress),
                },
                'PAGE_MARKER_02',
                {matchCase: false, wholeWord: false, useRegex: false},
            );
            expect(searched.results).toHaveLength(1);
            expect(pdftotextCalls).toEqual([]);
            expectNativeCommandSlotsFree();
        } finally {
            spawnSpy.mockRestore();
            await rm(tempDir, {recursive: true, force: true});
        }
    });
});
