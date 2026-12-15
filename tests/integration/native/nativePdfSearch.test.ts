import { EventEmitter, once } from 'node:events';
import { readFileSync, renameSync } from 'node:fs';
import { Worker } from 'node:worker_threads';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';
import { WasmJobCollector, wasmJobTelemetryRing } from '@wasm-runtime/wasmJobTelemetry';
import type { IPdfSearchPagesSpoolRange, TPdfSearchWorkerDirectCommand } from '@electron/features/search/pdfSearchWorkerOps';
import type { IDesktopEngineLane, IDesktopEngineLaneReadyInfo } from '@electron/utils/desktopEngineHostClient';
import type { IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';
import {
    mkdtemp,
    readFile,
    readdir,
    rm,
    writeFile,
} from 'node:fs/promises';
import {
    degrees,
    PDFDocument,
    PDFName,
    PDFString,
    StandardFonts,
} from 'pdf-lib';
import { tmpdir } from 'node:os';
import {
    join,
    resolve,
} from 'node:path';
import {
    afterAll,
    beforeAll,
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
import { executePdfSearchWorkerCommand } from '@electron/features/search/pdfSearchWorkerOps';
import * as pdfSearchWorkerClient from '@electron/features/search/pdfSearchWorkerClient';
import {
    runPdfSearchWorkerCommand,
    setPdfSearchLaneFactoryForTests,
    shutdownPdfSearchWorkers,
} from '@electron/features/search/pdfSearchWorkerClient';
import {
    ensureSearchIndex,
    searchIndexedDocument,
    searchPdfPages,
    type ISearchIndexedDocument,
    type IProvisionalSearchMatches,
} from '@electron/features/search/searchIndex';
import { pdfSearchDocument } from '@electron/features/search/main/ipc';
import { readPdfPageTexts, setPdfTextLaneFactoryForTests, streamPdfPageTexts } from '@electron/features/search/pdfPageTexts';
import { readDocumentTextSnapshot } from '@electron/features/ocr/main/documentText';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { buildPdfWithUnsupportedText, EXPECTED_VISIBLE_PDF_TEXT } from '@tests/helpers/pdfWithUnsupportedText';
import { getAppTempDir } from '@electron/utils/appTempDir';

let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await shutdownPdfPageOpsWorkers();
    await shutdownQpdfWasmWorkers();
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});
import * as nativeToolCommands from '@electron/native-tools/runNativeToolCommand';
import {
    createDocument,
    type IDocumentStore,
    type IPublicationPort,
} from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { hasPreservedDocumentTextIdentity } from '@electron/features/documents/main/registerDocumentRevisionInvalidationEffects';
import {
    openDocumentFromFile,
    runWithWorkingCopyReadBacking,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createEpochMs } from '@contracts/timestamps';
import {
    inspectPdfPageTextVisibility,
    openPdfPageTextVisibilitySession,
} from '@electron/pdf/inspectPdfPageTextVisibility';
import { runNativeToolCommand } from '@electron/native-tools/runNativeToolCommand';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import * as workerTasks from '@electron/utils/workerTask';
import { findPdfSearchMatches } from '@pdf-core/pdfSearchAlgorithms';
import { mainJobBroker } from '@electron/resources/jobBroker';

/** Every broker admission slot is free: no native command leases remain active or queued. */
function expectNativeCommandSlotsFree() {
    expect(mainJobBroker.getSnapshot()).toMatchObject({
        active: 0,
        queued: 0,
    });
}

function createBundledWorkerLane(start: IDesktopEngineLaneStartDescriptor): IDesktopEngineLane {
    const emitter = new EventEmitter();
    const readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
    const exitDeferred = Promise.withResolvers<number>();
    void readyDeferred.promise.catch(() => undefined);
    let exited = false;
    let terminated = false;
    let failure: Error | undefined;
    let worker: Worker | null = null;
    const pendingMessages: unknown[] = [];

    const markExited = (code: number) => {
        if (exited) {
            return;
        }
        exited = true;
        exitDeferred.resolve(code);
        emitter.emit('exit', code);
    };

    const fail = (error: unknown) => {
        const err = error instanceof Error ? error : new Error(String(error));
        failure ??= err;
        readyDeferred.reject(err);
        if (emitter.listenerCount('error') > 0) {
            emitter.emit('error', err);
        }
    };

    const bundleId = start.kind === 'pdf-search' ? 'pdf-search' : 'pdf-text';
    const workerPath = resolve('dist-electron', WORKER_BUNDLES_BY_ID[bundleId].fileName);

    const startup = start.wasm
        ? loadVerifiedWasmModule({
              role: start.wasm.role,
              filePath: start.wasm.filePath,
              expectedSha256: start.wasm.expectedSha256,
              expectedFileIdentity: start.wasm.expectedFileIdentity,
              cache: start.wasm.cache ?? true,
          }).then(({ module }) => ({ ...(start.workerData ?? {}), wasmModule: module }))
        : Promise.resolve(start.workerData ?? {});

    void startup.then(
        (workerData) => {
            if (terminated || exited) {
                markExited(0);
                return;
            }
            worker = new Worker(workerPath, {
                workerData,
                ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
            });
            worker.on('message', (payload: unknown) => emitter.emit('message', payload, {}));
            worker.on('error', (error: Error) => fail(error));
            worker.once('exit', (code: number) => markExited(code));
            readyDeferred.resolve({});
            for (const msg of pendingMessages.splice(0)) {
                worker.postMessage(msg);
            }
        },
        (error: unknown) => {
            fail(error);
            markExited(1);
        },
    );

    return Object.assign(emitter, {
        id: 1,
        family: start.kind === 'pdf-search' ? ('search' as const) : ('page-ops' as const),
        kind: start.kind,
        ready: readyDeferred.promise,
        get failure() {
            return failure;
        },
        get exited() {
            return exited;
        },
        exitProof: exitDeferred.promise,
        postMessage(message: unknown) {
            if (terminated || exited) {
                return;
            }
            if (worker !== null) {
                worker.postMessage(message);
            } else {
                pendingMessages.push(message);
            }
        },
        cancel() {
            // Terminated explicitly via terminate().
        },
        terminate() {
            terminated = true;
            pendingMessages.length = 0;
            if (exited) {
                return exitDeferred.promise;
            }
            if (worker !== null) {
                return worker.terminate().then(() => exitDeferred.promise);
            }
            markExited(0);
            return exitDeferred.promise;
        },
    });
}

beforeAll(() => {
    setPdfSearchLaneFactoryForTests((start) => createBundledWorkerLane(start));
    setPdfTextLaneFactoryForTests((start) => createBundledWorkerLane(start));
});

afterAll(async () => {
    await shutdownPdfSearchWorkers();
    setPdfSearchLaneFactoryForTests(null);
    setPdfTextLaneFactoryForTests(null);
});

describe('evb-pdf-search.wasm unified desktop worker', () => {
    it('reports private Search memory and actual index I/O on both terminal reply shapes', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-telemetry-'));
        const indexPath = join(directory, 'private.idx');
        const wasmModule = await loadPdfSearchWasmModule();
        const worker = new Worker(resolve('dist-electron', WORKER_BUNDLES_BY_ID['pdf-search'].fileName), { workerData: { wasmModule } });
        const documentRevision = 'rev-1';
        let id = 0;
        async function run(command: TPdfSearchWorkerDirectCommand) {
            const response = once(worker, 'message');
            worker.postMessage({ id: ++id, command });
            const [reply] = await response;
            expect(reply).toHaveProperty('id', id);
            return reply;
        }
        const statCommand = { op: 'stat', indexPath, documentRevision } as const;
        try {
            const error = await run({ ...statCommand, indexPath: directory });
            expect(error).toMatchObject({
                ok: false, nativeErrorCode: 'io', scope: 'search', generation: 0, peakLinearBytes: 0, retainedLinearBytes: 0,
                telemetry: { phases: { instantiateMs: null, executeMs: expect.any(Number) } },
            });
            const indexed = await run({
                ...statCommand, op: 'index', maxPageTextBytes: 1024, maxTotalTextBytes: 1024,
                pagesBuffer: encodePdfSearchPagesPayload([{ pageNumber: 1, text: 'PW02b desktop search' }]),
            });
            const indexBytes = (await readFile(indexPath)).byteLength;
            expect(indexed).toMatchObject({
                ok: true, scope: 'search', generation: 1, peakLinearBytes: expect.any(Number), retainedLinearBytes: expect.any(Number),
                data: { pageCount: 1, pagesWritten: 1 },
                telemetry: {
                    phases: { instantiateMs: expect.any(Number), executeMs: expect.any(Number) },
                    io: { hostReadCalls: 0, hostWriteCalls: 1, hostWriteBytes: indexBytes, physicalWriteBytes: indexBytes },
                },
            });
            expect(indexed.peakLinearBytes).toBeGreaterThan(0);
            expect(indexed.retainedLinearBytes).toBe(indexed.peakLinearBytes);
            expect(indexed.data).not.toHaveProperty('scope');
            expect(indexed.data).not.toHaveProperty('telemetry');

            const cached = await run(statCommand);
            expect(cached).toMatchObject({
                ok: true, generation: 1,
                telemetry: { phases: { instantiateMs: null }, io: { hostReadCalls: 0, physicalReadCalls: 0, hostWriteCalls: 0 } },
            });
            expect(cached.retainedLinearBytes).toBeGreaterThan(0);
            expect(cached.peakLinearBytes).toBeGreaterThanOrEqual(indexed.retainedLinearBytes);

            worker.postMessage({ control: 'evict', indexPath });
            const reloaded = await run(statCommand);
            expect(reloaded).toMatchObject({
                ok: true, generation: 1, data: cached.data,
                telemetry: { io: { hostReadCalls: 1, hostReadBytes: indexBytes, physicalReadBytes: indexBytes, hostWriteCalls: 0 } },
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
                io: { hostReadCalls: 1, hostReadBytes: indexBytes },
            });
            expect(JSON.stringify(record)).not.toContain('private');
        } finally {
            await Promise.all([worker.terminate(), shutdownPdfSearchWorkers()]);
            await rm(directory, { recursive: true, force: true });
        }
    });

    it('keeps the Search request peak on high-water disposal and advances the next binding', async () => {
        const runner = createPdfSearchWasmRunner(await loadPdfSearchWasmModule(), { highWaterBytes: 1 });
        const command = {
            op: 'searchPages', documentRevision: 'rev-1', query: 'hit', limit: 5, contextChars: 10,
            matchCase: true, wholeWord: false, useRegex: false,
            pagesBuffer: encodePdfSearchPagesPayload([{ pageNumber: 1, text: 'hit' }]),
        } as const;
        for (const generation of [1, 2]) {
            const telemetry = new WasmJobCollector();
            runner.beginRequest(telemetry);
            expect(await executePdfSearchWorkerCommand(runner, command, { telemetry })).toMatchObject({
                results: [{ pageNumber: 1 }],
            });
            const sample = runner.finishRequest();
            expect(sample).toMatchObject({ scope: 'search', generation, retainedLinearBytes: 0 });
            expect(sample.peakLinearBytes).toBeGreaterThan(65536);
            expect(telemetry.summary()).toMatchObject({ phases: { instantiateMs: expect.any(Number) }, io: { hostReadCalls: 0 } });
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
        const search = async (query: string) =>
            searchPdfPages(
                {
                    indexPath: '/unused/index',
                    documentRevision: 'revision',
                    async *readPages() {},
                },
                pages,
                query,
                {
                    limit: 500,
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
            );

        expect((await search(' needle')).results).toEqual([expect.objectContaining({
            pageNumber: 1,
            matchIndex: 0,
            startOffset: blank.length + 1,
            endOffset: blank.length + 8,
            excerpt: expect.objectContaining({ match: ' needle' }),
        })]);
        // A space in the query matches the line break; offsets count UTF-16 units.
        expect((await search('café résumé')).results).toEqual([expect.objectContaining({
            pageNumber: 2,
            startOffset: 9,
            endOffset: 20,
            excerpt: expect.objectContaining({ match: 'café\nrésumé' }),
        })]);
        expectNativeCommandSlotsFree();
    });

    it('builds an EVBSIDX4 index via a private spool with no leaked files in the index directory, supports full query modes, and detects stale revisions', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-pdf-search-wasm-'));
        const spoolDir = await mkdtemp(join(tmpdir(), 'evb-pdf-search-spool-'));
        const indexPath = join(directory, 'doc.evb-search-index');
        const spoolPath = join(spoolDir, 'pages.spool');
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
            await writeFile(spoolPath, pagesBuffer);
            const coverage = await runPdfSearchWorkerCommand({
                op: 'index',
                indexPath,
                documentRevision: 'rev-1',
                pageCount: 2,
                maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                pagesSpool: {
                    path: spoolPath,
                    offset: 0,
                    length: pagesBuffer.byteLength,
                },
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
                excerpt: expect.objectContaining({ match: 'Needle' }),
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
                excerpt: expect.objectContaining({ match: 'Café naïve' }),
            });

            const stale = await runPdfSearchWorkerCommand({
                op: 'stat',
                indexPath,
                documentRevision: 'rev-2',
            });
            expect(stale).toEqual({ stale: true });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
            await rm(spoolDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('refuses a truncated binary page record and keeps the warm worker reusable', async () => {
        const spoolDir = await mkdtemp(join(tmpdir(), 'evb-pdf-search-trunc-'));
        const spoolPath = join(spoolDir, 'pages.spool');
        try {
            const encoded = encodePdfSearchPagesPayload([{
                pageNumber: 1,
                text: 'a needle',
            }]);
            await writeFile(spoolPath, encoded);
            await expect(runPdfSearchWorkerCommand({
                op: 'searchPages',
                documentRevision: 'revision',
                query: 'needle',
                limit: 500,
                contextChars: 8,
                matchCase: false,
                wholeWord: false,
                useRegex: false,
                pagesSpool: {
                    path: spoolPath,
                    offset: 0,
                    length: Math.floor(encoded.byteLength / 2),
                },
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
                pagesSpool: {
                    path: spoolPath,
                    offset: 0,
                    length: encoded.byteLength,
                },
            }) as ISearchIndexResponse;
            expect(recovered.results).toHaveLength(1);
            expectNativeCommandSlotsFree();
        } finally {
            await rm(spoolDir, { recursive: true, force: true });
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
        for await (const page of streamPdfPageTexts(pdfPath, { visiblePageOnly: true })) {baselinePages.push(page);}
        expect(baselinePages).toHaveLength(2);
        const matches = baselinePages.flatMap(page => findPdfSearchMatches(page.text, '123 עולם abc')
            .map(match => ({
                pageNumber: page.pageNumber,
                text: page.text.slice(match.startOffset, match.endOffset),
            })));
        expect(matches).toEqual([
            { pageNumber: 1, text: '123 עולם abc' },
            { pageNumber: 2, text: '123 עולם abc' },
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
                    type: 'progress',
                    pageNumber: 1,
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
    });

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
                withEvbOcrText: true,
            });
            expect(oneShot.status).toBe('available');

            const session = openPdfPageTextVisibilitySession({
                pdfPath,
                pdfPageOpsBinary,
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
                return Buffer.from(await doc.save({ useObjectStreams: false }));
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
        const scannedSpoolRanges: Array<{ offset: number; length: number }> = [];
        const decodeSpoolRangePages = (spool: IPdfSearchPagesSpoolRange) => {
            const file = readFileSync(spool.path);
            const buf = new Uint8Array(file.buffer, file.byteOffset + spool.offset, spool.length);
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
                scannedSpoolRanges.push({ offset: command.pagesSpool.offset, length: command.pagesSpool.length });
                scannedPageNumbersPerCall.push(decodeSpoolRangePages(command.pagesSpool));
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
                            yield { pageNumber: i + 1, text: texts[i]! };
                        }
                    },
                },
                'needle',
                { matchCase: false, wholeWord: false, useRegex: false, limit: 2 },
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
                results: [expect.objectContaining({ pageNumber: 1, matchIndex: 0 })],
            });

            // Release page 2 -> provisional scan scans page 2 only (reaches limit=2, not yet truncated).
            pageGates[1]!.resolve();
            await vi.waitFor(() => expect(provisionalUpdates).toHaveLength(2));
            expect(provisionalUpdates[1]).toMatchObject({
                truncated: false,
                results: [
                    expect.objectContaining({ pageNumber: 1, matchIndex: 0 }),
                    expect.objectContaining({ pageNumber: 2, matchIndex: 1 }),
                ],
            });

            // Release page 3 -> provisional scan probes page 3 only and discovers overflow -> truncated: true!
            pageGates[2]!.resolve();
            await vi.waitFor(() => expect(provisionalUpdates).toHaveLength(3));
            expect(provisionalUpdates[2]).toMatchObject({
                truncated: true,
                results: [
                    expect.objectContaining({ pageNumber: 1, matchIndex: 0 }),
                    expect.objectContaining({ pageNumber: 2, matchIndex: 1 }),
                ],
            });

            // Release page 4 -> provisional search already finished, so page 4 is NEVER provisionally scanned.
            pageGates[3]!.resolve();
            const finalResponse = await searchPromise;
            expect(finalResponse.truncated).toBe(true);
            expect(finalResponse.results.map((hit) => ({ page: hit.pageNumber, index: hit.matchIndex }))).toEqual([
                { page: 1, index: 0 },
                { page: 2, index: 1 },
            ]);

            // Every provisional searchPages call received strictly disjoint, contiguous spool byte ranges.
            expect(scannedPageNumbersPerCall).toEqual([[1], [2], [3]]);
            expect(scannedSpoolRanges).toHaveLength(3);
            expect(scannedSpoolRanges[0]!.offset).toBe(0);
            expect(scannedSpoolRanges[1]!.offset).toBe(scannedSpoolRanges[0]!.offset + scannedSpoolRanges[0]!.length);
            expect(scannedSpoolRanges[2]!.offset).toBe(scannedSpoolRanges[1]!.offset + scannedSpoolRanges[1]!.length);
        } finally {
            workerSpy.mockRestore();
            await rm(tempDir, { recursive: true, force: true });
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
                p1.drawText('VisibleAlpha', { x: 20, y: 180, size: 14, font });
                p1.drawText('CroppedHidden', { x: 250, y: 180, size: 14, font });
                const p2 = doc.addPage([400, 260]);
                p2.drawText('SecondPageBeta', { x: 20, y: 180, size: 14, font });
                return doc;
            };

            const extractUtf8Bytes = async (pdfPath: string) => {
                const pages: Array<{ pageNumber: number; text: string }> = [];
                for await (const page of streamPdfPageTexts(pdfPath, { visiblePageOnly: true })) {
                    pages.push({ pageNumber: page.pageNumber, text: page.text });
                }
                return Buffer.from(JSON.stringify(pages), 'utf8');
            };

            const readPageOneGeometry = async (pdfPath: string) => {
                const oraclePdfinfo = resolveExternalPdfOracle('pdfinfo');
                const { stdout } = await runNativeToolCommand(oraclePdfinfo, ['-box', '-f', '1', '-l', '1', pdfPath], {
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
            expect(baseGeometry).toEqual({ rot: 0, renderedWidth: 200, renderedHeight: 260 });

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
            expect(rotatedGeometry).toEqual({ rot: 90, renderedWidth: 260, renderedHeight: 200 });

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
                const readPagesSpy = vi.fn(async function* (pages: Array<{ pageNumber: number; text: string }>) {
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
                        readPages: () => readPagesSpy([{ pageNumber: 1, text: 'VisibleAlpha' }]),
                    },
                    'VisibleAlpha',
                    { matchCase: false, wholeWord: false, useRegex: false },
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
                        readPages: () => readPagesSpy([{ pageNumber: 1, text: 'SHOULD_NOT_REINDEX' }]),
                    },
                    'VisibleAlpha',
                    { matchCase: false, wholeWord: false, useRegex: false },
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
                        readPages: () => readPagesSpy([{ pageNumber: 1, text: 'UpdatedAfterDelete' }]),
                    },
                    'UpdatedAfterDelete',
                    { matchCase: false, wholeWord: false, useRegex: false },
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
                            publish: async () => ({ status: 'published', witness: 'w1' }),
                        } satisfies IPublicationPort,
                    } satisfies IDocumentStore,
                    { ext: 'pdf', destination: basePdfPath },
                );
                await legacyDoc.close();
                const legacyRev1 = await searchIndexedDocument(
                    {
                        indexPath: join(tempDir, 'legacy.evb-search-index'),
                        documentRevision: '1',
                        textIdentity: null,
                        readPages: () => readPagesSpy([{ pageNumber: 1, text: 'LegacyOne' }]),
                    },
                    'LegacyOne',
                    { matchCase: false, wholeWord: false, useRegex: false },
                );
                expect(legacyRev1.results).toHaveLength(1);
                const callsBeforeLegacyRev2 = readPagesSpy.mock.calls.length;
                const legacyRev2 = await searchIndexedDocument(
                    {
                        indexPath: join(tempDir, 'legacy.evb-search-index'),
                        documentRevision: '2',
                        textIdentity: null,
                        readPages: () => readPagesSpy([{ pageNumber: 1, text: 'LegacyTwo' }]),
                    },
                    'LegacyTwo',
                    { matchCase: false, wholeWord: false, useRegex: false },
                );
                expect(legacyRev2.results).toHaveLength(1);
                expect(readPagesSpy).toHaveBeenCalledTimes(callsBeforeLegacyRev2 + 1);
            } finally {
                await setDocumentStoreRootForTests(null);
            }
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    async function createFortyPageMarkerPdf(tempDir: string, fileName = 'forty-pages.pdf', prefix = 'PAGE_MARKER') {
        const doc = await PDFDocument.create();
        const font = await doc.embedFont(StandardFonts.Helvetica);
        for (let i = 1; i <= 40; i += 1) {
            const page = doc.addPage([300, 200]);
            page.drawText(`${prefix}_${String(i).padStart(2, '0')} body text`, { x: 20, y: 120, size: 12, font });
        }
        const pdfPath = join(tempDir, fileName);
        await writeFile(pdfPath, await doc.save());
        return pdfPath;
    }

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
                                (payload as { type?: unknown }).type === 'progress'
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
                        for await (const page of streamPdfPageTexts(plainPdfPath, { signal: cancelController.signal })) {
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

            // 4b. Mid-stream source replacement on a 40-page PDF: replacing the file before page 10
            // rejects with the witness error, any yielded pages form a valid ascending pre-replacement
            // prefix, and zero pages from page 10 onward are yielded.
            const replaceablePdfPath = join(tempDir, 'forty-replaceable.pdf');
            await writeFile(replaceablePdfPath, await readFile(plainPdfPath));
            const replacementPdfPath = await createFortyPageMarkerPdf(tempDir, 'forty-replacement.pdf', 'REPLACEMENT_MARKER');
            let replacedMidWorker = false;
            const replaceWorkerSpy = vi
                .spyOn(workerTasks, 'runResultWorkerTask')
                .mockImplementation(((options: Parameters<typeof workerTasks.runResultWorkerTask>[0]) => {
                    return originalRunResultWorkerTask({
                        ...options,
                        onProgressMessage(payload: unknown) {
                            if (
                                !replacedMidWorker &&
                                typeof payload === 'object' &&
                                payload !== null &&
                                (payload as { type?: unknown; pageNumber?: unknown }).type === 'progress' &&
                                (payload as { pageNumber?: unknown }).pageNumber === 10
                            ) {
                                renameSync(replacementPdfPath, replaceablePdfPath);
                                replacedMidWorker = true;
                            }
                            return options.onProgressMessage?.(payload) ?? false;
                        },
                    } as never);
                }) as typeof workerTasks.runResultWorkerTask);
            const yieldedDuringReplace: Array<{ pageNumber: number; text: string }> = [];
            try {
                await expect(
                    (async () => {
                        for await (const page of streamPdfPageTexts(replaceablePdfPath)) {
                            yieldedDuringReplace.push({ pageNumber: page.pageNumber, text: page.text });
                        }
                    })(),
                ).rejects.toThrow('PDF source changed during text extraction');
            } finally {
                replaceWorkerSpy.mockRestore();
            }
            expect(replacedMidWorker).toBe(true);
            for (let index = 0; index < yieldedDuringReplace.length; index += 1) {
                const entry = yieldedDuringReplace[index]!;
                expect(entry.pageNumber).toBe(index + 1);
                expect(entry.pageNumber).toBeLessThan(10);
                expect(entry.text).toContain(`PAGE_MARKER_${String(entry.pageNumber).padStart(2, '0')}`);
                expect(entry.text).not.toContain('REPLACEMENT_MARKER');
            }
            expect(yieldedDuringReplace.some((entry) => entry.pageNumber >= 10 || entry.text.includes('REPLACEMENT_MARKER'))).toBe(false);
            expectNativeCommandSlotsFree();
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('indexes readable pages after an unsupported font and distinguishes unavailable from blank catalog pages', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-partial-text-'));
        try {
            const pdfPath = join(tempDir, 'mixed.pdf');
            await writeFile(pdfPath, await buildPdfWithUnsupportedText());
            expect(await readPdfPageTexts(pdfPath, [1, 2, 3, 4, 5])).toEqual(EXPECTED_VISIBLE_PDF_TEXT);
            const document: ISearchIndexedDocument = {
                indexPath: join(tempDir, 'mixed.evb-search-index'),
                documentRevision: 'mixed',
                readPages: (signal, _, onProgress) => streamPdfPageTexts(pdfPath, { signal, visiblePageOnly: true }, onProgress),
            };
            const search = await searchIndexedDocument(document, 'readable', { matchCase: false, wholeWord: false, useRegex: false });
            expect(search.results.map((result) => result.pageNumber)).toEqual([1, 3, 5]);
            expect(await ensureSearchIndex(document)).toMatchObject({
                pageCount: 5,
                pagesScanned: 5,
                pagesWritten: 3,
                incompleteText: true,
                missingTextPageSample: [2, 4],
                truncated: false,
            });
            await setDocumentStoreRootForTests(join(tempDir, 'store'));
            const opened = await openDocumentFromFile(pdfPath, {});
            const snapshot = await runWithWorkingCopyReadBacking(opened.ref, (physicalPath) =>
                readDocumentTextSnapshot(opened.ref, physicalPath, requireDocumentRevisionToken(opened.session.token()), 5),
            );
            expect(snapshot.pages).toMatchObject(EXPECTED_VISIBLE_PDF_TEXT.filter((page) => page.pageNumber !== 4));
            expectNativeCommandSlotsFree();
        } finally {
            await setDocumentStoreRootForTests(null);
            await rm(tempDir, { recursive: true, force: true });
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
            await runDesktopQpdfWasm({ command: 'fixture-encrypt', userPassword: '', ownerPassword: 'owner-secret', revision: 6, inputPath: plainPdfPath, outputPath: encryptedPdfPath });
            const encryptedBytes = await readFile(encryptedPdfPath);
            const stagedViews = async () => (await readdir(getAppTempDir())).filter((name) => name.startsWith('pdf-derived-decrypt-')).sort();
            const existingViews = await stagedViews();
            const encryptedPages = await readPdfPageTexts(encryptedPdfPath, [1, 40]);
            expect(encryptedPages.map((p) => p.pageNumber)).toEqual([1, 40]);
            expect(encryptedPages[0]!.text).toContain('PAGE_MARKER_01');
            expect(encryptedPages[1]!.text).toContain('PAGE_MARKER_40');
            expect(await stagedViews()).toEqual(existingViews);
            const seen: number[] = [];
            for await (const page of streamPdfPageTexts(encryptedPdfPath, { visiblePageOnly: true })) {
                seen.push(page.pageNumber);
                if (page.pageNumber === 3) {
                    break;
                }
            }
            expect(seen).toEqual([1, 2, 3]);
            expect(await readFile(encryptedPdfPath)).toEqual(encryptedBytes);
            expect(await stagedViews()).toEqual(existingViews);

            const lockedPath = join(tempDir, 'requires-password.pdf');
            await runDesktopQpdfWasm({ command: 'fixture-encrypt', userPassword: 'test', ownerPassword: 'owner-secret', revision: 6, inputPath: plainPdfPath, outputPath: lockedPath });
            await expect(readPdfPageTexts(lockedPath, [1])).rejects.toMatchObject({ code: 'needs-password' });
            expect(await stagedViews()).toEqual(existingViews);

            // Decryption can leave a warm page-ops lane charged for memory only.
            const broker = mainJobBroker.getSnapshot();
            expect(broker).toMatchObject({
                queued: 0,
                active: broker.parked.tokens,
                used: { cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: broker.parked.standaloneBytes },
            });
            await shutdownPdfPageOpsWorkers();
            expectNativeCommandSlotsFree();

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
                        streamPdfPageTexts(plainPdfPath, { signal, visiblePageOnly: true, lastPage: pageCount ?? 2 }, onProgress),
                },
                'PAGE_MARKER_02',
                { matchCase: false, wholeWord: false, useRegex: false },
            );
            expect(searched.results).toHaveLength(1);
            expect(pdftotextCalls).toEqual([]);
            expectNativeCommandSlotsFree();
        } finally {
            spawnSpy.mockRestore();
            await rm(tempDir, { recursive: true, force: true });
        }
    });
});
