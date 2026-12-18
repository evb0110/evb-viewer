import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as v from 'valibot';

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

function displayListResult(data: unknown) {
    return {
        output: null,
        report: { pageCount: 0, bytes: 0, data, appended: false },
    };
}

describe('browserPageOps readPageDisplayList engine transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        engineRun.mockReset();
    });

    afterEach(() => {
        vi.doUnmock('@contracts/pdfPageDisplayList');
        vi.unstubAllGlobals();
    });

    it('dispatches readPageDisplayList through evb-engine with pageNumber and afterPage=0', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n')]);
        engineRun.mockResolvedValueOnce(displayListResult([]));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 7 });

        expect(result).toEqual({ commands: [] });
        expect(engineRun).toHaveBeenCalledExactlyOnceWith(
            { kind: 'pdf-operation', options: { operation: 'readPageDisplayList', pages: [7], afterPage: 0 } },
            [source],
            undefined,
        );
    });

    it('returns {commands: null} for unsupported JSON null, preserves native failures, and rejects malformed output', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        engineRun
            .mockResolvedValueOnce(displayListResult(null))
            .mockRejectedValueOnce(Object.assign(new Error('broken cross-reference'), { code: 'corrupt-xref' }))
            .mockResolvedValueOnce(displayListResult({ commands: [] }))
            .mockResolvedValueOnce(displayListResult(42))
            .mockResolvedValueOnce(displayListResult('not-an-array'));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({ commands: null });
        expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });
        for (let i = 0; i < 3; i++) {
            expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Document engine returned malformed output' },
            });
        }
    });

    it('validates non-empty command arrays through PDF_PAGE_DISPLAY_LIST_SCHEMA', async () => {
        vi.doMock('@contracts/pdfPageDisplayList', () => ({
            PDF_PAGE_DISPLAY_LIST_SCHEMA: v.array(
                v.strictObject({
                    kind: v.literal('rect'),
                    x: v.pipe(v.number(), v.finite()),
                }),
            ),
        }));

        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        engineRun
            .mockResolvedValueOnce(displayListResult([{ kind: 'rect', x: 12 }]))
            .mockResolvedValueOnce(displayListResult([{ kind: 'unknown', x: 12 }]));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS } = await import('@contracts/browserPageOpsWorker');

        const valid = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 2 });
        expect(valid).toEqual({ commands: [{ kind: 'rect', x: 12 }] });
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, valid).success).toBe(true);

        const invalid = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 2 });
        expect(invalid).toEqual({
            status: 'failed',
            error: { code: 'invalid-request', message: 'Document engine returned malformed output' },
        });
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, { commands: [{ kind: 'unknown', x: 12 }] }).success,
        ).toBe(false);
    });
});
