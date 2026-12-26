import { createHash } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IOcrCompleteResult, TOcrSearchablePdfPages } from '@contracts/electronApiOcr';
import { EARLY_PRINT_MODEL_CODES, getOcrModelDownloadUrl, type TOcrModelCode } from '@contracts/ocrLanguages';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';

// Stand-ins for the models a job reads, so a test download is a few bytes.
const TEST_MODEL_CODES = ['eng', 'rus', 'ell', 'grc', 'heb', ...EARLY_PRINT_MODEL_CODES] as const satisfies readonly TOcrModelCode[];
const testModelBytes = (code: TOcrModelCode) => new TextEncoder().encode(code);

const STORAGE_FULL_ERRORS = [
    ['QuotaExceededError', () => new DOMException('The quota has been exceeded.', 'QuotaExceededError')],
    [
        "Firefox's NS_ERROR_DOM_QUOTA_REACHED",
        () => Object.assign(new Error('Persistent storage maximum size reached'), { name: 'NS_ERROR_DOM_QUOTA_REACHED' }),
    ],
] as const;

function pinModelsToTestBytes() {
    vi.doMock('@contracts/ocrLanguages', async (importOriginal) => {
        const actual = await importOriginal<typeof import('@contracts/ocrLanguages')>();
        const pinned = (read: (code: TOcrModelCode) => number | string) =>
            Object.fromEntries(TEST_MODEL_CODES.map((code) => [code, read(code)]));
        return {
            ...actual,
            OCR_LANGUAGE_MODEL_BYTES: { ...actual.OCR_LANGUAGE_MODEL_BYTES, ...pinned((code) => testModelBytes(code).byteLength) },
            OCR_LANGUAGE_MODEL_SHA256: {
                ...actual.OCR_LANGUAGE_MODEL_SHA256,
                ...pinned((code) => createHash('sha256').update(testModelBytes(code)).digest('hex')),
            },
        };
    });
}

function stubModelCache(
    options: {
        cached?: readonly TOcrModelCode[];
        putError?: () => unknown;
    } = {},
) {
    const codeByUrl = new Map(TEST_MODEL_CODES.map((code) => [getOcrModelDownloadUrl(code), code]));
    const stored = new Map((options.cached ?? []).map((code) => [getOcrModelDownloadUrl(code), testModelBytes(code)]));
    const fetchModel = vi.fn(async (url: string) => new Response(testModelBytes(codeByUrl.get(url)!).slice()));
    const put = vi.fn(async (url: string, response: Response) => {
        if (options.putError) {
            throw options.putError();
        }
        stored.set(url, new Uint8Array(await response.arrayBuffer()));
    });
    vi.stubGlobal('fetch', fetchModel);
    vi.stubGlobal('Worker', function Worker() {});
    vi.stubGlobal('caches', {
        open: async () => ({
            match: async (url: string) => {
                const bytes = stored.get(url);
                return bytes ? new Response(bytes.slice()) : undefined;
            },
            put,
            delete: async (url: string) => stored.delete(url),
        }),
    });
    return { fetchModel, put };
}

function mockOcrEngineAndStore(
    options: {
        pageCount?: number;
        neededModels?: string[];
        optionalModels?: string[];
        runEngineError?: () => unknown;
        storeError?: () => unknown;
        outcome?: string;
        /** Runs while the job stores the finished result. */
        onStoring?: () => Promise<unknown>;
        revisionError?: () => unknown;
    } = {},
) {
    const events: string[] = [];
    const hold = { release: async () => void events.push('release'), keep: () => void events.push('keep') };
    const runBrowserEngine = vi.fn(async (job: { kind: string; options: { selectOnly?: boolean } }) => {
        if (job.options.selectOnly) {
            return {
                output: null,
                report: {
                    outcome: 'selected',
                    pageCount: options.pageCount ?? 1,
                    requestedPages: 1,
                    recognizedPages: 0,
                    neededModels: options.neededModels ?? ['eng'],
                    optionalModels: options.optionalModels ?? [],
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                },
            };
        }
        if (options.runEngineError) {
            throw options.runEngineError();
        }
        return {
            hold,
            output: new Blob([new Uint8Array(120)]),
            report: {
                outcome: options.outcome ?? 'written',
                pageCount: options.pageCount ?? 1,
                requestedPages: 1,
                recognizedPages: 1,
                neededModels: options.neededModels ?? ['eng'],
                optionalModels: options.optionalModels ?? [],
                errors: [],
                diagnostics: [],
                omittedCount: 0,
                resultSha256: 'a'.repeat(64),
            },
        };
    });
    vi.doMock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine }));
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        BROWSER_DOCUMENT_CHUNK_SIZE: 64 * 1024,
        getBrowserDocumentFileName: () => 'in.pdf',
        browserDocumentStore: {
            keepsFiles: async () => true,
            assertDocumentRevisionCurrent: async () => {
                if (runBrowserEngine.mock.calls.some(([job]) => !job.options.selectOnly) && options.revisionError) {
                    throw options.revisionError();
                }
            },
            readableRevision: async () => ({
                token: 'drt1:browser:doc:1',
                blob: new Blob([new Uint8Array(100)]),
                instance: 1,
                byteRevision: 1,
            }),
            stageAppend: vi.fn(async () => null),
            discardAppend: vi.fn(async () => undefined),
            createStoredDocument: vi.fn(async () => {
                if (options.storeError) {
                    throw options.storeError();
                }
                await options.onStoring?.();
                events.push('stored');
                return requireDocumentRef('browser://documents/staged/out.pdf');
            }),
            remove: vi.fn(async () => undefined),
        },
    }));
    return { runBrowserEngine, events };
}

async function runOcrRequest(
    requestId: string,
    selection: TOcrSearchablePdfPages = [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
) {
    const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
    const completed = Promise.withResolvers<IOcrCompleteResult>();
    const stop = browserOcrCapability.onComplete((result) => completed.resolve(result));
    try {
        const started = await browserOcrCapability.createSearchablePdf(
            requireDocumentRef(`browser://documents/${requestId}/in.pdf`),
            selection,
            requireRequestId(requestId),
            { renderDpi: 150 },
        );
        expect(started.started).toBe(true);
        return await completed.promise;
    } finally {
        stop();
    }
}

function expectStorageFullEnd(terminal: IOcrCompleteResult) {
    expect(terminal.success).toBe(false);
    expect(terminal.errorEnvelope).toMatchObject({
        code: 'OCR_STORAGE_QUOTA_EXCEEDED',
        message: 'OCR_STORAGE_QUOTA_EXCEEDED',
        retryable: false,
    });
}

afterEach(() => {
    vi.unstubAllGlobals();
    for (const path of [
        '@contracts/ocrLanguages',
        '@app/platform/browserDocumentStore',
        '@app/platform/browser-api/runBrowserEngine',
        '@app/composables/useTypedI18n',
    ]) {
        vi.doUnmock(path);
    }
    vi.resetModules();
});

describe('browser OCR admission against the document', () => {
    it('refuses a page past the end of a one-page document before preparing any model', async () => {
        pinModelsToTestBytes();
        const { fetchModel } = stubModelCache();
        mockOcrEngineAndStore({ pageCount: 1 });

        const terminal = await runOcrRequest('ocr-page-past-end', [{ pageNumber: requirePageNumber(2), languages: ['eng'] }]);

        expect(terminal).toMatchObject({
            success: false,
            errors: ['pages: page 2 is outside the document, which has 1 page'],
            errorEnvelope: { code: 'OCR_INVALID_PAYLOAD', retryable: false },
        });
        expect(fetchModel).not.toHaveBeenCalled();
    });
});

describe('browser OCR with full site storage', () => {
    it('ends the job with a non-retryable OCR_STORAGE_QUOTA_EXCEEDED envelope the workspace localizes', async () => {
        pinModelsToTestBytes();
        const { fetchModel } = stubModelCache({ putError: () => new DOMException('The quota has been exceeded.', 'QuotaExceededError') });
        mockOcrEngineAndStore();

        const terminal = await runOcrRequest('ocr-full-storage');

        expectStorageFullEnd(terminal);
        expect(fetchModel).toHaveBeenCalledOnce();
        const { EN_MESSAGE_SCHEMA } = await import('@i18n-app');
        vi.doMock('@app/composables/useTypedI18n', () => ({
            useTypedI18n: () => ({
                t: (key: string) =>
                    key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown>)[part], EN_MESSAGE_SCHEMA),
            }),
        }));
        const { useOcrErrorLocalizer } = await import('@app/composables/useOcrErrorLocalizer');
        expect(useOcrErrorLocalizer().localizeOcrError(terminal, 'errors.ocr.start')).toBe(
            'Browser storage is full, so text recognition could not continue. Free space for this site and try again.',
        );
    });

    it.each(STORAGE_FULL_ERRORS)('ends the job as storage full when the engine reports %s', async (_name, storeError) => {
        pinModelsToTestBytes();
        stubModelCache({ cached: ['eng'] });
        mockOcrEngineAndStore({ runEngineError: storeError });

        expectStorageFullEnd(await runOcrRequest('ocr-engine-quota'));
    });

    it('leaves a finished result with its host while it is only staged, or cannot be', async () => {
        pinModelsToTestBytes();
        stubModelCache({ cached: ['eng'] });
        const stored = mockOcrEngineAndStore();
        expect((await runOcrRequest('ocr-stored')).success).toBe(true);
        expect(stored.events).toEqual(['stored']);

        vi.resetModules();
        const full = mockOcrEngineAndStore({ storeError: () => new DOMException('full', 'QuotaExceededError') });
        expectStorageFullEnd(await runOcrRequest('ocr-not-stored'));
        expect(full.events[0]).toBe('keep');
    });

    it('leaves a finished result with its host when the document changed before it was staged', async () => {
        pinModelsToTestBytes();
        stubModelCache({ cached: ['eng'] });
        const { events } = mockOcrEngineAndStore({ revisionError: () => new Error('The document changed') });
        expect((await runOcrRequest('ocr-outdated')).success).toBe(false);
        expect(events).toEqual(['keep']);
    });

    it('releases a finished result its reader cancelled, and one without text', async () => {
        pinModelsToTestBytes();
        stubModelCache({ cached: ['eng'] });
        const cancelled = mockOcrEngineAndStore({
            onStoring: async () =>
                (await import('@app/platform/browser-api/browserOcrCapability')).browserOcrCapability.cancel(
                    requireRequestId('ocr-cancelled'),
                ),
        });
        expect((await runOcrRequest('ocr-cancelled')).errors).toEqual(['OCR was canceled']);
        expect(cancelled.events).toEqual(['stored', 'release']);

        vi.resetModules();
        const empty = mockOcrEngineAndStore({ outcome: 'no-text-recognized' });
        expect((await runOcrRequest('ocr-no-text')).success).toBe(false);
        expect(empty.events).toEqual(['release']);
    });

    it('prepares the full 4-language closure (including ell -> grc) and maps Safari/Cache Storage QuotaExceededError to non-retryable OCR_STORAGE_QUOTA_EXCEEDED', async () => {
        pinModelsToTestBytes();
        const quotaUrl = getOcrModelDownloadUrl('grc');
        const requestedUrls: string[] = [];
        const cached = new Set<string>();
        const fetchModel = vi.fn(async (url: string) => {
            requestedUrls.push(url);
            const code = TEST_MODEL_CODES.find((candidate) => getOcrModelDownloadUrl(candidate) === url)!;
            return new Response(testModelBytes(code).slice());
        });
        const put = vi.fn(async (url: string) => {
            if (url === quotaUrl) {
                throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
            }
            cached.add(url);
        });
        vi.stubGlobal('fetch', fetchModel);
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {
            open: async () => ({
                match: async (url: string) => {
                    if (!cached.has(url)) {
                        return undefined;
                    }
                    const code = TEST_MODEL_CODES.find((candidate) => getOcrModelDownloadUrl(candidate) === url)!;
                    return new Response(testModelBytes(code).slice());
                },
                put,
                delete: async (url: string) => cached.delete(url),
            }),
        });
        const { runBrowserEngine } = mockOcrEngineAndStore({ neededModels: ['eng', 'rus', 'ell', 'heb'] });

        const terminal = await runOcrRequest('ocr-4lang-quota', [
            { pageNumber: requirePageNumber(1), languages: ['eng', 'rus', 'ell', 'heb'] },
        ]);

        expectStorageFullEnd(terminal);
        // The sub-language `grc` (from `ell`) was attempted as part of the 4-language closure and never retried on QuotaExceededError.
        expect(requestedUrls.filter((url) => url === quotaUrl)).toHaveLength(1);
        // Only the preflight call ran; the real OCR call never started.
        expect(runBrowserEngine).toHaveBeenCalledTimes(1);
        expect(runBrowserEngine.mock.calls[0]?.[0]).toMatchObject({ kind: 'ocr', options: { selectOnly: true } });
    });

    it('completes English browser OCR when optional early-print models hit storage quota (R08-2)', async () => {
        pinModelsToTestBytes();
        const { fetchModel } = stubModelCache({
            cached: ['eng'],
            putError: () => new DOMException('The quota has been exceeded.', 'QuotaExceededError'),
        });
        const { runBrowserEngine } = mockOcrEngineAndStore({
            neededModels: ['eng'],
            optionalModels: ['ita_old', 'fra'],
        });

        const terminal = await runOcrRequest('ocr-optional-quota', [{ pageNumber: requirePageNumber(1), languages: ['eng'] }]);

        expect(terminal.success).toBe(true);
        expect(fetchModel).toHaveBeenCalled();
        expect(runBrowserEngine).toHaveBeenCalledTimes(2);
        expect(runBrowserEngine.mock.calls[1]?.[0]).toMatchObject({ kind: 'ocr', options: { models: ['eng'] } });
    });
});
