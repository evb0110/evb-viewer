import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { requireRequestId } from '@contracts/shared';
import type { IPdfConformanceFactsWire } from '@contracts/pdfPageOpsWire.generated';

const state = vi.hoisted(() => ({
    sourceBytes: new Uint8Array(),
    revision: 'rev-1',
    conformance: {
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        hasAcroForm: false,
        hasXfa: false,
        hasAcroFormFields: false,
        needsRendering: false,
        pdfaLevel: null,
        pdfaMetadataReason: 'absent',
    } as IPdfConformanceFactsWire,
    engineCalls: [] as Array<{ kind: string; operation?: string }>,
    assertRevisionCalls: 0,
    events: [] as string[],
    stageFits: false,
    onOptimized: undefined as (() => void) | undefined,
    fingerprintError: undefined as Error | undefined,
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    getBrowserDocumentFileName: () => 'book.pdf',
    browserDocumentStore: {
        readableRevision: async () => ({ blob: new Blob([state.sourceBytes as Uint8Array<ArrayBuffer>]), token: state.revision }),
        assertDocumentRevisionCurrent: async (_path: string, token: string) => {
            state.assertRevisionCalls += 1;
            if (token !== state.revision) {
                throw createStaleRevisionError({ message: 'stale revision' });
            }
        },
        getSourceRef: async () => null,
        keepsFiles: async () => true,
        createStoredDocument: async () => {
            if (state.stageFits) {
                return 'browser://documents/staged/book.pdf';
            }
            throw new DOMException('full', 'QuotaExceededError');
        },
        readableBlob: async () => new Blob(['%PDF-']),
        remove: async () => void state.events.push('remove'),
    },
}));

vi.mock('@app/platform/browser/browserStagedArtifact', () => ({
    createBrowserStoreStagedArtifact: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserSaveTargets', () => ({
    savePdfAsFromWorkingCopy: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserFilePickerAdapter', () => ({
    BrowserFileWriteOutcomeError: class extends Error {
        externalWriteCommitted = false;
    },
    pickSaveTarget: vi.fn(),
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: async (job: { kind: string; options?: { operation?: string } }) => {
        const operation = job.options?.operation;
        state.engineCalls.push({ kind: job.kind, ...(operation === undefined ? {} : { operation }) });
        if (job.kind === 'pdf-operation' && operation === 'conformance') {
            return {
                output: null,
                report: { pageCount: 1, bytes: 0, appended: false, data: state.conformance },
            };
        }
        if (job.kind === 'pdf-operation' && operation === 'inspectPdfOptimize') {
            return {
                output: null,
                report: {
                    pageCount: 1,
                    bytes: 0,
                    appended: false,
                    data: {
                        format: 'evb-pdf-inspect-optimize',
                        pageCount: 1,
                        samplePageNumber: 1,
                        bytesBreakdown: {
                            jpegImages: 42_000,
                            flateOrRawImages: 0,
                            monochromeImages: 0,
                            otherImages: 0,
                            fonts: 1200,
                            contentStreams: 300,
                            thumbnails: 0,
                            other: 800,
                        },
                        isPartial: false,
                        imageSummary: {
                            imageCount: 1,
                            jpegCount: 1,
                            flateOrRawCount: 0,
                            monochromeCount: 0,
                            minDpi: 300,
                            maxDpi: 300,
                            medianDpi: 300,
                        },
                        pageSummary: { scannedEligiblePages: 0, mixedPages: 1, vectorOrTextOnlyPages: 0 },
                    },
                },
            };
        }
        if (job.kind === 'fingerprint') {
            if (state.fingerprintError) {
                throw state.fingerprintError;
            }
            return { output: null, report: { bytes: 5, sha256: 'a'.repeat(64) } };
        }
        if (job.kind === 'optimize') {
            state.onOptimized?.();
            return {
                output: new Blob(['%PDF-']),
                report: { outcome: 'ready', warnings: [], originalBytes: 10, optimizedBytes: 5, optimizedPages: 1, pageCount: 1 },
                hold: { release: async () => void state.events.push('release'), keep: () => void state.events.push('keep') },
            };
        }
        throw new Error(`Unexpected browser engine call: ${job.kind}/${String(operation)}`);
    },
}));

describe('optimizeBrowserPdfAsCopy preflight', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        state.revision = 'rev-1';
        state.stageFits = false;
        state.onOptimized = undefined;
        state.fingerprintError = undefined;
        state.engineCalls = [];
        state.assertRevisionCalls = 0;
        state.conformance = {
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
            hasAcroFormFields: false,
            needsRendering: false,
            pdfaLevel: null,
            pdfaMetadataReason: 'absent',
        };
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
    });

    it('leaves a finished candidate with its host when it cannot be stored', async () => {
        const { prepareBrowserOptimizedPdfCandidate } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        state.events.length = 0;
        await prepareBrowserOptimizedPdfCandidate(requireDocumentRef('browser://documents/book/book.pdf'), { preset: 'highQuality' }).catch(
            () => undefined,
        );
        expect(state.events).toEqual(['keep']);
    });

    it.each([
        { name: 'published', failure: undefined, events: ['publish', 'release', 'remove'] },
        {
            name: 'not written to a full disk',
            failure: new DOMException('full', 'QuotaExceededError'),
            events: ['publish', 'keep', 'remove'],
        },
    ])('keeps the host copy of a direct save until its file is written: $name', async ({ failure, events }) => {
        const { optimizeBrowserPdfAsCopy } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        state.stageFits = true;
        state.events.length = 0;
        vi.mocked(savePdfAsFromWorkingCopy).mockImplementationOnce(async () => {
            state.events.push('publish');
            if (failure) {
                throw failure;
            }
            return requireDocumentRef('browser://documents/saved/book.pdf');
        });
        await optimizeBrowserPdfAsCopy(
            requireDocumentRef('browser://documents/book/book.pdf'),
            { preset: 'highQuality' },
            undefined,
            undefined,
            { target: { canceled: false, fileName: 'book.pdf', handle: null } },
        ).catch(() => undefined);
        expect(state.events).toEqual(events);
    });

    const bookRef = requireDocumentRef('browser://documents/book/book.pdf');
    const direct = async () =>
        (await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy')).optimizeBrowserPdfAsCopy(
            bookRef,
            { preset: 'highQuality' },
            undefined,
            undefined,
            { target: { canceled: false, fileName: 'book.pdf', handle: null } },
        );
    const candidate = async () =>
        (await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy')).prepareBrowserOptimizedPdfCandidate(
            bookRef,
            { preset: 'highQuality' },
            requireRequestId('optimize-ends'),
        );

    it.each([
        { name: 'direct save', run: direct },
        { name: 'candidate', run: candidate },
    ])('leaves a finished copy with its host when the document changed before it was staged: $name', async ({ run }) => {
        state.stageFits = true;
        state.events.length = 0;
        state.onOptimized = () => {
            state.revision = 'rev-2';
        };
        await expect(run()).rejects.toThrow('stale revision');
        expect(state.events).toEqual(['keep']);
    });

    it('leaves a finished candidate with its host when its staged copy cannot be read back', async () => {
        state.stageFits = true;
        state.events.length = 0;
        state.fingerprintError = new Error('unreadable');
        await expect(candidate()).rejects.toThrow('unreadable');
        expect(state.events).toEqual(['remove', 'keep']);
    });

    it('releases a finished candidate its reader cancelled', async () => {
        const { cancelBrowserPdfOptimize } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        state.stageFits = true;
        state.events.length = 0;
        state.onOptimized = () => void cancelBrowserPdfOptimize(requireRequestId('optimize-ends'));
        await expect(candidate()).resolves.toMatchObject({ outcome: 'cancelled' });
        expect(state.events).toEqual(['release']);
    });

    it('releases a direct save whose file was written before it failed', async () => {
        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        const { BrowserFileWriteOutcomeError } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        state.stageFits = true;
        state.events.length = 0;
        vi.mocked(savePdfAsFromWorkingCopy).mockRejectedValueOnce(
            Object.assign(new BrowserFileWriteOutcomeError(new Error('late'), true), { externalWriteCommitted: true }),
        );
        await expect(direct()).rejects.toThrow();
        expect(state.events[0]).toBe('release');
    });

    it.each([
        { name: 'refused by its reader', revision: 'rev-1', events: ['release', 'remove'] },
        { name: 'outrun by an edit', revision: 'rev-2', events: ['release'] },
    ])('ends a ready candidate: $name', async ({ revision, events }) => {
        const { discardBrowserOptimizedPdfCandidate } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        state.stageFits = true;
        state.events.length = 0;
        const ready = await candidate();
        if (ready.outcome !== 'ready') {
            throw new Error('expected a candidate');
        }
        state.revision = revision;
        await expect(discardBrowserOptimizedPdfCandidate(ready.candidateId)).resolves.toBe(true);
        expect(state.events).toEqual(events);
        await expect(discardBrowserOptimizedPdfCandidate(ready.candidateId)).resolves.toBe(false);
    });

    it('inspects a document through evb-engine for choosing a preset', async () => {
        const { inspectBrowserPdfForOptimization } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');

        const inspection = await inspectBrowserPdfForOptimization(requireDocumentRef('/browser/source.pdf'));

        expect(inspection.fileBytes).toBe(state.sourceBytes.byteLength);
        expect(inspection.pageCount).toBe(1);
        expect(inspection.samplePageNumber).toBe(1);
        expect(inspection.imageSummary.imageCount).toBeGreaterThan(0);
        expect(inspection.bytesBreakdown.jpegImages).toBeGreaterThan(0);
        expect(inspection.pdfaLevel).toBeNull();
        expect('format' in inspection).toBe(false);
        expect(state.engineCalls).toEqual([
            { kind: 'pdf-operation', operation: 'conformance' },
            { kind: 'pdf-operation', operation: 'inspectPdfOptimize' },
        ]);
        expect(state.assertRevisionCalls).toBe(1);
    });

    it('refuses signed PDFs before inspection and returns pdfaLevel for PDF/A consent', async () => {
        const { inspectBrowserPdfForOptimization } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');

        state.conformance = { ...state.conformance, isSigned: true };
        await expect(inspectBrowserPdfForOptimization(requireDocumentRef('/browser/source.pdf'))).rejects.toThrow(
            'Optimize PDF does not rewrite a signed PDF',
        );
        expect(state.engineCalls).toEqual([{ kind: 'pdf-operation', operation: 'conformance' }]);

        state.engineCalls = [];
        state.conformance = { ...state.conformance, isSigned: false, pdfaLevel: 'PDF/A-2B', pdfaMetadataReason: 'present' };
        const pdfaInspection = await inspectBrowserPdfForOptimization(requireDocumentRef('/browser/source.pdf'));
        expect(pdfaInspection.pdfaLevel).toBe('PDF/A-2B');
    });
});
