import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireRequestId } from '@contracts/shared';
import { requirePageNumber } from '@contracts/pageNumbers';
import { cast } from '@tests/helpers/cast';
import { isRecord } from '@contracts/runtimeGuards';
import type { IOcrCompleteResult, IOcrSearchablePdfOptions, TOcrSearchablePdfPages } from '@contracts/electronApiOcr';

describe('browser OCR capability', () => {
    beforeAll(async () => {
        // The first import transforms the whole browser platform, which takes
        // seconds on a loaded machine. Pay that once here so the wiring budget
        // below measures the wiring, not the transform.
        const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined);
        try {
            await import('@app/platform/browserPlatformApi');
        } finally {
            consoleError.mockRestore();
        }
    });

    it('refuses OCR with its reason when the browser cannot run the engine', async () => {
        vi.stubGlobal('Worker', undefined);
        try {
            const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');

            await expect(browserOcrCapability.getLanguages()).resolves.toEqual([]);
            await expect(
                browserOcrCapability.createSearchablePdf(
                    requireDocumentRef('browser://documents/a/in.pdf'),
                    [
                        {
                            pageNumber: requirePageNumber(1),
                            languages: ['eng'],
                        },
                    ],
                    requireRequestId('request-2'),
                ),
            ).resolves.toMatchObject({
                started: false,
                errorEnvelope: {
                    code: 'OCR_BROWSER_UNSUPPORTED',
                    message: 'OCR_BROWSER_UNSUPPORTED',
                },
            });
        } finally {
            vi.unstubAllGlobals();
        }
    });
});

describe('OCR request validation parity across desktop, browser and the assistant', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });
    });
    afterEach(() => {
        vi.doUnmock('@app/platform/browser-api/browserOcrJob');
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    async function loadEntryPoints() {
        const recognized: Array<{ selection: unknown; options: unknown }> = [];
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async (input: { selection: unknown; options: unknown }) => {
                recognized.push({ selection: input.selection, options: input.options });
                return { kind: 'nothing-written', targeted: false, errors: [], diagnostics: [] };
            }),
        }));
        const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
        const { validateCreateSearchablePdfPayload } = await import('@electron/features/ocr/contracts');
        const { OCR_PLATFORM_FEATURE } = await import('@contracts/ocrPlatformFeature');
        const { parseAgentOcrRunOptions } = await import('@contracts/agentOcr');
        const { validateMcpToolArguments } = await import('@contracts/mcp/mcpToolDefinitions');
        // The decoder the desktop registrar runs on every ocr:createSearchablePdf invoke.
        const decodeIpcArgs = OCR_PLATFORM_FEATURE.ipcCodecs[OCR_PLATFORM_FEATURE.invokeChannels.createSearchablePdf]!.decodeArgs;
        let requestNumber = 0;
        return {
            recognized,
            desktop(pages: unknown, options?: unknown) {
                try {
                    const [sourcePdfPath, decodedPages, requestId, decodedOptions] = decodeIpcArgs(
                        options === undefined
                            ? ['/tmp/source.pdf', pages, 'parity-request']
                            : ['/tmp/source.pdf', pages, 'parity-request', options],
                    );
                    return validateCreateSearchablePdfPayload(sourcePdfPath, decodedPages, requestId, decodedOptions);
                } catch (error) {
                    return (error as Error).message;
                }
            },
            /** The assistant's MCP call, as the advertised schema checks it; its reason follows the field path. */
            mcp(input: unknown) {
                try {
                    const validated: unknown = validateMcpToolArguments('evb_run_action', { id: 'ocr.start', input });
                    return isRecord(validated) ? validated.input : validated;
                } catch (error) {
                    return (error as Error).message;
                }
            },
            async browser(pages: unknown, options?: unknown) {
                requestNumber += 1;
                const started = await browserOcrCapability.createSearchablePdf(
                    requireDocumentRef(`browser://documents/parity-${requestNumber}/in.pdf`),
                    cast<TOcrSearchablePdfPages>(pages),
                    requireRequestId(`parity-${requestNumber}`),
                    cast<IOcrSearchablePdfOptions>(options),
                );
                return started.started ? started : started.error;
            },
            agent(options: unknown) {
                try {
                    return parseAgentOcrRunOptions(options);
                } catch (error) {
                    return (error as Error).message;
                }
            },
        };
    }

    it.each([
        { languages: ['hebx'], reason: 'Unsupported OCR language: hebx' },
        { languages: ['hebx', 'eng'], reason: 'Unsupported OCR language: hebx' },
        { languages: ['eng', 'fra', 'deu', 'spa', 'ita'], reason: 'OCR recognition accepts at most 4 languages per request' },
        { languages: [' eng '], reason: 'Unsupported OCR language:  eng ' },
        { languages: ['eng', 'eng'], reason: 'Duplicate OCR language: eng' },
        { languages: [], reason: 'Choose an OCR language to recognize' },
    ])('refuses languages $languages everywhere: $reason', async ({ languages, reason }) => {
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 2, languages };
        expect(entry.desktop(selection)).toBe(reason);
        await expect(entry.browser(selection)).resolves.toBe(reason);
        expect(entry.agent({ languages })).toBe(reason);
        expect(entry.mcp({ languages })).toBe(`evb_run_action arguments did not match its advertised schema: /languages ${reason}`);
        expect(entry.recognized).toEqual([]);
    });

    it('rounds a fractional render DPI and reads a bare page list identically on desktop and in the browser', async () => {
        const entry = await loadEntryPoints();
        const pages = [{ pageNumber: 2, languages: ['eng'] }];
        for (const options of [{ renderDpi: 299.6 }, 299.6]) {
            expect(entry.desktop({ pages }, options)).toMatchObject({ pages, options: { renderDpi: 300 } });
            await expect(entry.browser({ pages }, options)).resolves.toMatchObject({ started: true });
        }
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(2));
        expect(entry.recognized).toEqual([
            { selection: pages, options: { renderDpi: 300 } },
            { selection: pages, options: { renderDpi: 300 } },
        ]);
    });

    it('refuses duplicate explicit pages and orders the rest ascending everywhere, before any job starts', async () => {
        const entry = await loadEntryPoints();
        const duplicates = [
            { pageNumber: 1, languages: ['eng'] },
            { pageNumber: 1, languages: ['eng'] },
        ];
        expect(entry.desktop(duplicates)).toBe('pages lists page 1 more than once');
        await expect(entry.browser(duplicates)).resolves.toBe('pages lists page 1 more than once');
        expect(entry.desktop({ kind: 'pages', pages: duplicates })).toBe('pages.pages lists page 1 more than once');
        await expect(entry.browser({ kind: 'pages', pages: duplicates })).resolves.toBe('pages.pages lists page 1 more than once');
        expect(entry.recognized).toEqual([]);

        const unordered = [
            { pageNumber: 3, languages: ['eng'] },
            { pageNumber: 1, languages: ['eng'] },
        ];
        const ordered = [unordered[1], unordered[0]];
        expect(entry.desktop(unordered)).toMatchObject({ pages: ordered });
        await expect(entry.browser(unordered)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.selection).toEqual(ordered);
    });

    it('reads only options the request itself carries, and refuses a non-boolean acknowledgement everywhere', async () => {
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 1, languages: ['eng'] };
        const inherited: unknown = Object.create({ supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, renderDpi: 600 });
        expect(entry.desktop(selection, inherited)).toMatchObject({ options: {} });
        await expect(entry.browser(selection, inherited)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.options).toEqual({});

        for (const supersessionPolicy of ['replace-evb', 'replace-all']) {
            const options = { supersessionPolicy, replaceAllAcknowledged: 'yes' };
            expect(entry.desktop(selection, options)).toBe('ocrOptions.replaceAllAcknowledged must be a boolean');
            await expect(entry.browser(selection, options)).resolves.toBe('ocrOptions.replaceAllAcknowledged must be a boolean');
            expect(entry.agent(options)).toBe('replaceAllAcknowledged must be a boolean');
            expect(entry.mcp(options)).toBe(
                'evb_run_action arguments did not match its advertised schema: /replaceAllAcknowledged replaceAllAcknowledged must be a boolean',
            );
        }
        expect(entry.recognized).toHaveLength(1);
    });

    it('refuses pages that together ask for more than 4 languages across one request', async () => {
        const entry = await loadEntryPoints();
        const validFourAcrossPages = [
            { pageNumber: 1, languages: ['eng', 'rus'] },
            { pageNumber: 2, languages: ['ell', 'heb'] },
        ];
        expect(entry.desktop(validFourAcrossPages)).toMatchObject({ pages: validFourAcrossPages });
        await expect(entry.browser(validFourAcrossPages)).resolves.toMatchObject({ started: true });

        const pages = [
            { pageNumber: 1, languages: ['eng', 'rus'] },
            { pageNumber: 2, languages: ['ell', 'heb'] },
            { pageNumber: 3, languages: ['fra'] },
        ];
        const reason = 'OCR recognition accepts at most 4 languages per request';
        expect(entry.desktop(pages)).toBe(reason);
        await expect(entry.browser(pages)).resolves.toBe(reason);
    });

    it('refuses unsupported page segmentation and unacknowledged replace-all everywhere', async () => {
        const { UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM } = await import('@contracts/agentOcr');
        const { OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM } = await import('@contracts/electronApiOcr');
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 1, languages: ['eng'] };
        for (const pageSegmentationMode of [0, 2, 12, 14]) {
            expect(entry.desktop(selection, { pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            await expect(entry.browser(selection, { pageSegmentationMode })).resolves.toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.agent({ pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.mcp({ pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        }
        // The assistant's advertised schema has no null mode, and its parser agrees.
        expect(entry.agent({ pageSegmentationMode: null })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        expect(entry.mcp({ pageSegmentationMode: null })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        for (const options of [
            { supersessionPolicy: 'replace-all' },
            { supersessionPolicy: 'replace-all', replaceAllAcknowledged: false },
        ]) {
            expect(entry.desktop(selection, options)).toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            await expect(entry.browser(selection, options)).resolves.toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            expect(entry.agent(options)).toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            expect(entry.mcp(options)).toBe(
                `evb_run_action arguments did not match its advertised schema: / ${OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM}`,
            );
        }
        expect(entry.recognized).toEqual([]);
    });

    it('merges overlapping page ranges and keeps acknowledged options identically on desktop and in the browser', async () => {
        const entry = await loadEntryPoints();
        const selection = {
            kind: 'ranges',
            ranges: [
                { firstPage: 5, lastPage: 6 },
                { firstPage: 1, lastPage: 3 },
                { firstPage: 2, lastPage: 4 },
                { firstPage: 9, lastPage: 9 },
            ],
            languages: ['eng'],
        };
        const options = { pageSegmentationMode: 6, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true };
        expect(entry.desktop(selection, options)).toMatchObject({
            pages: {
                kind: 'ranges',
                ranges: [
                    { firstPage: 1, lastPage: 6 },
                    { firstPage: 9, lastPage: 9 },
                ],
                languages: ['eng'],
            },
            options,
        });
        await expect(entry.browser(selection, options)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]).toEqual({
            selection: {
                kind: 'ranges',
                ranges: [
                    { firstPage: 1, lastPage: 6 },
                    { firstPage: 9, lastPage: 9 },
                ],
                languages: ['eng'],
            },
            options,
        });
        expect(entry.agent({ languages: ['eng'], ...options })).toEqual({ languages: ['eng'], ...options });
        expect(entry.mcp({ languages: ['eng'], ...options })).toEqual({ languages: ['eng'], ...options });
    });
});

describe('browser OCR lifecycle, staging, revision guards, and admission', () => {
    const docRef = requireDocumentRef('browser://documents/lifecycle/book.pdf');
    const rev1 = requireDocumentRevisionToken('drt1:browser:doc:1');
    const rev2 = requireDocumentRevisionToken('drt1:browser:doc:2');

    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });
    });

    afterEach(() => {
        for (const path of [
            '@app/platform/browser-api/browserOcrJob',
            '@app/platform/browserDocumentStore',
            '@app/utils/managedDocuments',
        ]) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    it('commits incremental append staged results with ocrApplied, enforces revision guards, and refuses concurrent jobs until ack', async () => {
        const commitAppend = vi.fn(async () => undefined);
        const discardAppend = vi.fn(async () => undefined);
        let runCount = 0;
        const jobGate = Promise.withResolvers<void>();

        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                commitAppend,
                discardAppend,
                write: vi.fn(async () => true),
                readableBlob: vi.fn(),
                remove: vi.fn(async () => undefined),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async () => {
                runCount += 1;
                if (runCount === 1) {
                    await jobGate.promise;
                }
                return {
                    kind: 'written',
                    stage: { kind: 'append', lease: `lease-${runCount}` },
                    length: 256,
                    sha256: 'a'.repeat(64),
                    sourceRevisionToken: rev1,
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                };
            }),
        }));

        const { browserOcrCapability, commitBrowserOcrResult } = await import('@app/platform/browser-api/browserOcrCapability');
        const completed: IOcrCompleteResult[] = [];
        const stop = browserOcrCapability.onComplete((result) => completed.push(result));
        try {
            const firstStart = await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-req-1'),
            );
            expect(firstStart.started).toBe(true);

            // Second request on the same document while running is refused with backpressure.
            const whileRunning = await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-req-2'),
            );
            expect(whileRunning).toMatchObject({
                started: false,
                errorEnvelope: { code: 'OCR_QUEUE_BACKPRESSURE', retryable: true },
            });

            jobGate.resolve();
            await vi.waitFor(() => expect(completed).toHaveLength(1));
            const terminalA = completed[0]!;
            expect(terminalA.success).toBe(true);
            if (!terminalA.success) {
                throw new Error('expected success');
            }

            // Still refused while staged result awaits apply/ack.
            const whileStaged = await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-req-3'),
            );
            expect(whileStaged).toMatchObject({
                started: false,
                errorEnvelope: { code: 'OCR_QUEUE_BACKPRESSURE', retryable: true },
            });

            // Stale revision is rejected.
            await expect(commitBrowserOcrResult(docRef, terminalA.pdfPath, rev2)).rejects.toThrow('The document changed after OCR read it');

            // Matching revision commits with ocrApplied: true, and double commit is rejected.
            await expect(commitBrowserOcrResult(docRef, terminalA.pdfPath, terminalA.sourceDocumentRevisionToken)).resolves.toBe(true);
            expect(commitAppend).toHaveBeenCalledWith(docRef, terminalA.sourceDocumentRevisionToken, 'lease-1', { ocrApplied: true });
            await expect(commitBrowserOcrResult(docRef, terminalA.pdfPath, terminalA.sourceDocumentRevisionToken)).rejects.toThrow(
                'The OCR result does not belong to this document',
            );

            // Acknowledge releases the staged slot so a follow-up OCR run can start.
            await expect(
                browserOcrCapability.acknowledgeResultFile(requireRequestId('ocr-req-1'), terminalA.pdfPath, docRef, rev1),
            ).resolves.toEqual({ cleaned: true });
            expect(discardAppend).toHaveBeenCalledWith(docRef, 'lease-1');

            const nextStart = await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-req-4'),
            );
            expect(nextStart.started).toBe(true);
            await vi.waitFor(() => expect(completed).toHaveLength(2));
            const terminalB = completed[1]!;
            expect(terminalB.success).toBe(true);
            if (terminalB.success) {
                await expect(commitBrowserOcrResult(docRef, terminalB.pdfPath, terminalB.sourceDocumentRevisionToken)).resolves.toBe(true);
                expect(commitAppend).toHaveBeenLastCalledWith(docRef, terminalB.sourceDocumentRevisionToken, 'lease-2', {
                    ocrApplied: true,
                });
                await browserOcrCapability.acknowledgeResultFile(requireRequestId('ocr-req-4'), terminalB.pdfPath, docRef, rev1);
            }
        } finally {
            stop();
        }
    });

    it('commits non-append full PDF outputs through browserDocumentStore.write and cleans up transient docs on ack', async () => {
        const stagedRef = requireDocumentRef('browser://documents/staged/full-ocr.pdf');
        const fullBlob = new Blob(['%PDF-1.7\nfull\n%%EOF\n'], { type: 'application/pdf' });
        const write = vi.fn(async () => true);
        const remove = vi.fn(async () => undefined);
        const markSearchablePdf = vi.fn();

        vi.doMock('@app/utils/managedDocuments', () => ({ markSearchablePdf }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                commitAppend: vi.fn(),
                discardAppend: vi.fn(),
                readableBlob: vi.fn(async () => fullBlob),
                write,
                remove,
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async () => ({
                kind: 'written',
                stage: { kind: 'document', stagedRef },
                length: fullBlob.size,
                sha256: 'b'.repeat(64),
                sourceRevisionToken: rev1,
                errors: [],
                diagnostics: [],
                omittedCount: 0,
            })),
        }));

        const { browserOcrCapability, commitBrowserOcrResult } = await import('@app/platform/browser-api/browserOcrCapability');
        const completed = Promise.withResolvers<IOcrCompleteResult>();
        const stop = browserOcrCapability.onComplete((result) => completed.resolve(result));
        try {
            await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-full-doc'),
            );
            const terminal = await completed.promise;
            expect(terminal.success).toBe(true);
            if (!terminal.success) {
                throw new Error('expected success');
            }
            await expect(commitBrowserOcrResult(docRef, terminal.pdfPath, rev1)).resolves.toBe(true);
            expect(write).toHaveBeenCalledWith(docRef, fullBlob, { expectedDocumentRevisionToken: rev1 });
            expect(markSearchablePdf).toHaveBeenCalledWith(docRef, true);

            await expect(
                browserOcrCapability.acknowledgeResultFile(requireRequestId('ocr-full-doc'), terminal.pdfPath, docRef, rev1),
            ).resolves.toEqual({ cleaned: true });
            expect(remove).toHaveBeenCalledWith(stagedRef);
        } finally {
            stop();
        }
    });

    const committed = async () => ({});
    const stale = async () => Promise.reject(new Error('stale'));
    type TCapability = typeof import('@app/platform/browser-api/browserOcrCapability');
    interface IHeldEnd {
        name: string;
        commit: () => Promise<unknown>;
        end: (capability: TCapability, pdfPath: TDocumentRef) => Promise<unknown>;
        events: string[];
    }
    const requestId = requireRequestId('ocr-held');
    const applyOwn = ({ commitBrowserOcrResult }: TCapability, pdfPath: TDocumentRef) =>
        commitBrowserOcrResult(docRef, pdfPath, rev1).catch(() => undefined);
    const acknowledge = ({ browserOcrCapability }: TCapability, pdfPath: TDocumentRef) =>
        browserOcrCapability.acknowledgeResultFile(requestId, pdfPath, docRef, rev1);
    it.each<IHeldEnd>([
        {
            name: 'taken over',
            commit: committed,
            end: async (capability, pdfPath) => {
                await applyOwn(capability, pdfPath);
                await acknowledge(capability, pdfPath);
            },
            events: ['commit', 'release', 'discard', 'release'],
        },
        {
            name: 'failed in the commit',
            commit: stale,
            end: applyOwn,
            events: ['commit', 'keep'],
        },
        {
            name: 'failed before the commit',
            commit: committed,
            end: acknowledge,
            events: ['discard', 'keep'],
        },
        {
            name: 'failed as the document is at another revision',
            commit: committed,
            end: async (capability, pdfPath) => {
                await expect(
                    capability.commitBrowserOcrResult(docRef, pdfPath, requireDocumentRevisionToken('drt1:browser:doc:9')),
                ).rejects.toThrow('changed after OCR read it');
                await acknowledge(capability, pdfPath);
            },
            events: ['discard', 'keep'],
        },
        {
            name: 'released after a cancellation',
            commit: committed,
            end: ({ browserOcrCapability }, pdfPath) => browserOcrCapability.acknowledgeResultFile(requestId, pdfPath),
            events: ['discard', 'release'],
        },
    ])('ends a held result: $name', async ({ commit, end, events: expected }) => {
        const events: string[] = [];
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                commitAppend: () => {
                    events.push('commit');
                    return commit();
                },
                discardAppend: async () => void events.push('discard'),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: async () => ({
                kind: 'written',
                stage: { kind: 'append', lease: 'lease' },
                hold: { release: async () => void events.push('release'), keep: () => void events.push('keep') },
                length: 256,
                sha256: 'a'.repeat(64),
                sourceRevisionToken: rev1,
                errors: [],
                diagnostics: [],
                omittedCount: 0,
            }),
        }));
        const capability = await import('@app/platform/browser-api/browserOcrCapability');
        const completed = Promise.withResolvers<IOcrCompleteResult>();
        const stop = capability.browserOcrCapability.onComplete((result) => completed.resolve(result));
        await capability.browserOcrCapability.createSearchablePdf(
            docRef,
            [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
            requestId,
        );
        const terminal = await completed.promise;
        stop();
        expect(events).toEqual([]);
        if (!terminal.success) {
            throw new Error('expected success');
        }
        await end(capability, terminal.pdfPath);
        expect(events).toEqual(expected);
    });

    it('discards staged append if canceled right as runBrowserOcrJob returns and maps OCR_DOCUMENT_TOO_LARGE cleanly', async () => {
        const discardAppend = vi.fn(async () => undefined);
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                commitAppend: vi.fn(),
                discardAppend,
                remove: vi.fn(async () => undefined),
            },
        }));
        const runBrowserOcrJob = vi.fn();
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({ runBrowserOcrJob }));

        const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
        const completed: IOcrCompleteResult[] = [];
        const stop = browserOcrCapability.onComplete((result) => completed.push(result));
        try {
            runBrowserOcrJob.mockImplementationOnce(async ({ signal }: { signal: AbortSignal }) => {
                await new Promise<void>((resolve) => {
                    signal.addEventListener('abort', () => resolve(), { once: true });
                });
                return {
                    kind: 'written',
                    stage: { kind: 'append', lease: 'lease-canceled' },
                    length: 120,
                    sha256: 'c'.repeat(64),
                    sourceRevisionToken: rev1,
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                };
            });

            await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-cancel-race'),
            );
            await vi.waitFor(() => expect(runBrowserOcrJob).toHaveBeenCalledTimes(1));
            await expect(browserOcrCapability.cancel(requireRequestId('ocr-cancel-race'))).resolves.toEqual({ canceled: true });
            await vi.waitFor(() => expect(completed).toHaveLength(1));
            expect(completed[0]).toMatchObject({ success: false, errors: ['OCR was canceled'] });
            expect(discardAppend).toHaveBeenCalledWith(docRef, 'lease-canceled');

            runBrowserOcrJob.mockRejectedValueOnce(
                Object.assign(new Error('Document exceeds browser limit'), { code: 'OCR_DOCUMENT_TOO_LARGE' }),
            );
            await browserOcrCapability.createSearchablePdf(
                docRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                requireRequestId('ocr-too-large'),
            );
            await vi.waitFor(() => expect(completed).toHaveLength(2));
            expect(completed[1]).toMatchObject({
                success: false,
                errorEnvelope: { code: 'OCR_DOCUMENT_TOO_LARGE', retryable: false },
            });
        } finally {
            stop();
        }
    });
});
