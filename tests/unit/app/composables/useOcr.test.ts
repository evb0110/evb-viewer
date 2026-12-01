import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {beforeEach, describe, expect, it, vi} from 'vitest';
import {effectScope} from 'vue';
import type {IOcrCompleteResult} from '@contracts/electronApiOcr';
import {requireDocumentRef} from '@contracts/documentRef';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireJobId, type TRequestId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';

const completeListeners = new Set<(result: IOcrCompleteResult) => void>();
const browserLoggerMock = vi.hoisted(() => ({
    debug: vi.fn(),
    info: vi.fn(),
    warn: vi.fn(),
    error: vi.fn(),
}));
const terminal = vi.hoisted(() => ({result: null as Omit<IOcrCompleteResult, 'requestId'> | null}));
const platformApi = createElectronPlatformApiFixture({
    ocr: {
        getLanguages: vi.fn(async () => []),
        onProgress: vi.fn(() => () => undefined),
        onComplete: vi.fn((listener: (result: IOcrCompleteResult) => void) => {
            completeListeners.add(listener);
            return () => completeListeners.delete(listener);
        }),
        createSearchablePdf: vi.fn(async (...args: unknown[]) => {
            const requestId = args[2] as TRequestId;
            setTimeout(() => {
                for (const listener of [...completeListeners]) {
                    listener({...terminal.result!, requestId} as IOcrCompleteResult);
                }
            });
            return {
                started: true as const,
                jobId: requireJobId(`ocr-job-${requestId}`),
            };
        }),
    },
});

vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => platformApi}));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({t: (key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`)}),
}));
vi.mock('@app/utils/browserLogger', () => ({BrowserLogger: browserLoggerMock}));
vi.stubGlobal('useToast', () => ({add: vi.fn()}));

const {useOcr} = await import('@app/composables/useOcr');

describe('useOcr', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        completeListeners.clear();
    });

    // The completion the desktop job manager sends when every page read without words.
    it('tells the user a page kept its text when OCR read no words on it, without reporting a failure', async () => {
        terminal.result = {
            success: false,
            errors: [],
            diagnostics: [
                {
                    code: 'OCR_NO_TEXT_RECOGNIZED',
                    severity: 'warning',
                    pageNumber: requirePageNumber(1),
                    message: 'No text was recognized on the page; it keeps its existing text layer',
                },
            ],
        };
        const scope = effectScope();
        const ocr = scope.run(() => useOcr())!;
        try {
            await ocr.runOcr(1, 1, requireDocumentRef('/documents/blank-scan.pdf'));

            expect(ocr.error.value).toBe('ocr.diagnostic.noTextRecognized:{"page":1}');
            expect(ocr.results.value.searchablePdfResult).toBeNull();
            expect(browserLoggerMock.error).not.toHaveBeenCalled();
        } finally {
            scope.stop();
        }
    });

    // Only a run that broke is reported as an error; an envelope that names an
    // expected outcome (a model the network did not deliver) is a warning.
    it.each([
        {name: 'a page failure', errors: ['engine failed on page 1'], envelope: undefined, level: 'error'},
        {name: 'an internal error', errors: [], envelope: 'OCR_INTERNAL_ERROR', level: 'error'},
        {name: 'a model download failure', errors: [], envelope: 'OCR_MODEL_DOWNLOAD_FAILED', level: 'warn'},
    ] as const)('logs $name at $level', async ({errors, envelope, level}) => {
        terminal.result = {
            success: false,
            errors: [...errors],
            ...(envelope === undefined
                ? {}
                : {errorEnvelope: {code: envelope, message: 'OCR stopped', retryable: true, details: {timestamp: requireEpochMs(1)}}}),
        };
        const scope = effectScope();
        const ocr = scope.run(() => useOcr())!;
        try {
            await ocr.runOcr(1, 1, requireDocumentRef('/documents/scan.pdf'));

            const backendReports = (['error', 'warn'] as const).flatMap((logged) =>
                browserLoggerMock[logged].mock.calls.filter((call) => String(call[1]).startsWith('OCR backend reported')).map(() => logged),
            );
            expect(backendReports).toEqual([level]);
        } finally {
            scope.stop();
        }
    });
});
