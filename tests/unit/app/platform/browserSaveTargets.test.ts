import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {SavePublicationError} from '@document-store/saveDocument';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requireEpochMs} from '@contracts/timestamps';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {createBrowserStoreStagedArtifact, sha256Hex} from '@app/platform/browser/browserStagedArtifact';
import {BrowserFileWriteOutcomeError} from '@app/platform/browser-api/browserFilePickerAdapter';
import type * as BrowserQpdfEngineClient from '@app/platform/browser-api/browserQpdfEngineClient';
import {cast} from '@tests/helpers/cast';

const qpdfMock = vi.hoisted(() => ({runBrowserQpdfCommand: vi.fn()}));

vi.mock('@app/platform/browser-api/browserQpdfEngineClient', async (importOriginal) => ({
    ...(await importOriginal<typeof BrowserQpdfEngineClient>()),
    runBrowserQpdfCommand: (...args: unknown[]) => qpdfMock.runBrowserQpdfCommand(...args),
}));

// The engine's range SHA-256 runs in a worker; here it is the same digest over the Blob's bytes.
vi.mock('@app/platform/browser-api/browserPageOpsCore', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserPageOpsCore')>()),
    sha256PdfSourceFile: async (source: Blob) => ({
        sha256: createHash('sha256')
            .update(new Uint8Array(await source.arrayBuffer()))
            .digest('hex'),
        byteLength: source.size,
    }),
}));

describe('finishBrowserPdfCandidate', () => {
    const source = Uint8Array.from({length: 10}, (_, index) => index + 1);
    const rewriteResult = (output: Uint8Array | null, exitCode = 0) => ({
        exitCode,
        stdout: '',
        stderr: '',
        output,
    });
    const checkResult = (exitCode: number) => ({
        exitCode,
        stdout: exitCode === 2 ? '' : 'checking document.pdf\nNo syntax or stream encoding errors found',
        stderr: exitCode === 2 ? 'damaged' : '',
        output: null,
    });

    function answerQpdf(rewrite: unknown, checkExitCode = 0) {
        qpdfMock.runBrowserQpdfCommand.mockImplementation(async (command: string) => {
            if (command === 'lossless-rewrite') {
                if (rewrite instanceof Error) {
                    throw rewrite;
                }
                return rewrite;
            }
            return checkResult(checkExitCode);
        });
    }

    beforeEach(() => {
        qpdfMock.runBrowserQpdfCommand.mockReset();
    });

    it('keeps a smaller rewrite that passes its own full check and leaves the input intact', async () => {
        const candidate = Uint8Array.of(9, 9, 9);
        answerQpdf(rewriteResult(candidate, 3));
        const {finishBrowserPdfCandidate} = await import('@app/platform/browser-api/browserSaveTargets');

        await expect(finishBrowserPdfCandidate(source, {fileName: 'kept.pdf'})).resolves.toBe(candidate);

        expect(qpdfMock.runBrowserQpdfCommand.mock.calls[0]?.[2]).toMatchObject({priority: 'batch'});
        const rewriteInput = qpdfMock.runBrowserQpdfCommand.mock.calls[0]?.[1] as Uint8Array;
        expect(rewriteInput).not.toBe(source);
        expect(rewriteInput.buffer).not.toBe(source.buffer);
        expect([...source]).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        expect(qpdfMock.runBrowserQpdfCommand.mock.calls.map(([command]) => command)).toEqual(['lossless-rewrite', 'check']);
    });

    it.each([
        ['an equal-size rewrite', rewriteResult(new Uint8Array(10)), 0],
        ['a larger rewrite', rewriteResult(new Uint8Array(11)), 0],
        ['an empty rewrite', rewriteResult(new Uint8Array()), 0],
        ['no rewrite output', rewriteResult(null), 0],
        ['a failed rewrite exit', rewriteResult(Uint8Array.of(1), 2), 0],
        ['a rewrite that throws', new Error('engine ran out of memory'), 0],
        ['a candidate that fails its full check', rewriteResult(Uint8Array.of(1)), 2],
    ])('retains the input after %s', async (_label, rewrite, checkExitCode) => {
        answerQpdf(rewrite, checkExitCode);
        const {finishBrowserPdfCandidate} = await import('@app/platform/browser-api/browserSaveTargets');

        await expect(finishBrowserPdfCandidate(source, {fileName: 'kept.pdf'})).resolves.toBeNull();
    });

    it('throws an abort instead of retaining the input', async () => {
        const controller = new AbortController();
        qpdfMock.runBrowserQpdfCommand.mockImplementation(async () => {
            controller.abort(new DOMException('Optimize was canceled', 'AbortError'));
            throw new Error('engine stopped');
        });
        const {finishBrowserPdfCandidate} = await import('@app/platform/browser-api/browserSaveTargets');

        await expect(
            finishBrowserPdfCandidate(source, {
                fileName: 'kept.pdf',
                signal: controller.signal,
            }),
        ).rejects.toMatchObject({name: 'AbortError'});
    });

    it('does not start qpdf after an abort', async () => {
        const {finishBrowserPdfCandidate} = await import('@app/platform/browser-api/browserSaveTargets');

        await expect(
            finishBrowserPdfCandidate(source, {
                fileName: 'kept.pdf',
                signal: AbortSignal.abort(),
            }),
        ).rejects.toMatchObject({name: 'AbortError'});
        expect(qpdfMock.runBrowserQpdfCommand).not.toHaveBeenCalled();
    });
});

describe('browser save target publication facts', () => {
    const workingRef = requireDocumentRef('browser://documents/work-doc/document.pdf');
    const sourceRef = requireDocumentRef('browser://documents/source-doc/document.pdf');
    const revision = {
        version: 1 as const,
        token: requireDocumentRevisionToken('drt1:browser:work-doc:2'),
        documentRef: workingRef,
        authority: 'browser-document-store' as const,
        contentRevision: 2,
        mintedAt: requireEpochMs(1),
    };

    function stubDownloadBackedWorkingEntry() {
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'paper.pdf',
                doc: {
                    state: () => ({
                        destination: 'download:paper.pdf',
                        baseline: 'content-v2:baseline',
                    }),
                },
            }),
        );
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValue(null);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getDocumentRevision').mockResolvedValue(revision);
    }

    async function stagedOptimizeOutput(blob: Blob, bytes: Uint8Array) {
        const ref = requireDocumentRef('browser://documents/staged-out/document.pdf');
        const stagedRevision = {
            ...revision,
            token: requireDocumentRevisionToken('drt1:browser:staged-out:1'),
            documentRef: ref,
            contentRevision: 1,
        };
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({saveName: 'paper.pdf', saveKind: 'pdf', saveHandle: null});
        vi.spyOn(browserDocumentStore, 'getDocumentRevision').mockResolvedValue(stagedRevision);
        vi.spyOn(browserDocumentStore, 'readableBlob').mockResolvedValue(blob);
        vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({size: bytes.byteLength, modifiedAt: 1});
        return createBrowserStoreStagedArtifact(browserDocumentStore, ref, {
            leaseId: 'lease-1',
            sha256: await sha256Hex(bytes),
            validations: {
                qpdfCheck: true,
                qpdfResult: {isValid: true, tool: 'qpdf', errors: [], warnings: []},
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
        });
    }

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('returns ok=true with externalWriteCommitted=true and refresh-failed warning when manifest acknowledgement fails after publish', async () => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockResolvedValue({
            status: 'saved',
            revision: {id: 2, file: 'r2.pdf', length: 12, witness: 'content-v2:published'},
            externalWriteCommitted: true,
            acknowledgmentError: new Error('OPFS manifest ack failed'),
            pendingPublish: {destination: 'download:paper.pdf', witness: 'content-v2:published'},
        });
        const {saveWorkingBytesToSourceStructured} = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, {expectedDocumentRevisionToken: revision.token});

        expect(result).toEqual({
            ok: true,
            externalWriteCommitted: true,
            workingCopyRefreshed: false,
            documentRevision: revision,
            validation: null,
            warning: {
                reason: 'refresh-failed',
                message: 'OPFS manifest ack failed',
            },
        });
    });

    it('returns ok=true with externalWriteCommitted=true and refresh-failed warning when post-publish source copy refresh fails', async () => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValue(
            cast({
                ref: sourceRef,
                doc: {},
                saveHandle: null,
            }),
        );
        vi.spyOn(browserDocumentStore, 'replaceContent').mockRejectedValue(new Error('Recent copy quota full'));
        vi.spyOn(browserDocumentStore, 'unload').mockImplementation(() => undefined);
        vi.spyOn(browserDocumentStore, 'save').mockResolvedValue({
            status: 'saved',
            revision: {id: 2, file: 'r2.pdf', length: 12, witness: 'content-v2:published'},
        });
        const {saveWorkingBytesToSourceStructured} = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, {expectedDocumentRevisionToken: revision.token});

        expect(result).toEqual({
            ok: true,
            externalWriteCommitted: true,
            workingCopyRefreshed: false,
            documentRevision: revision,
            validation: null,
            warning: {
                reason: 'refresh-failed',
                message: 'Recent copy quota full',
            },
        });
    });

    it.each([
        [
            'SavePublicationError(null)',
            new SavePublicationError(new Error('handle close outcome unknown'), {
                externalWriteCommitted: null,
                pendingPublish: {destination: 'handle:doc', witness: 'content-v2:staged'},
            }),
        ],
        ['BrowserFileWriteOutcomeError(null)', new BrowserFileWriteOutcomeError(new Error('close failed without abort'), null)],
    ])('preserves externalWriteCommitted=null on unverified write (%s)', async (_label, thrown) => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockRejectedValue(thrown);
        const {saveWorkingBytesToSourceStructured} = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, {expectedDocumentRevisionToken: revision.token});

        expect(result).toEqual({
            ok: false,
            reason: 'write-failed',
            message: thrown.message,
            externalWriteCommitted: null,
            validation: null,
        });
    });

    it('preserves externalWriteCommitted=false when publish fails before staging', async () => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockRejectedValue(
            new SavePublicationError(new Error('permission denied before write'), {externalWriteCommitted: false}),
        );
        const {saveWorkingBytesToSourceStructured} = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, {expectedDocumentRevisionToken: revision.token});

        expect(result).toEqual({
            ok: false,
            reason: 'write-failed',
            message: 'permission denied before write',
            externalWriteCommitted: false,
            validation: null,
        });
    });

    it('tags post-publication Save As adoption failure with externalWriteCommitted=true', async () => {
        const writable = {
            write: vi.fn(async () => undefined),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        };
        const handle = cast<FileSystemFileHandle>({
            name: 'saved-copy.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => writable),
        });
        const stagedBytes = Uint8Array.of(37, 80, 68, 70);
        const stagedOutput = await stagedOptimizeOutput(new Blob([stagedBytes]), stagedBytes);
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockRejectedValue(new Error('OPFS adoption failed'));
        const {savePdfAsFromWorkingCopy} = await import('@app/platform/browser-api/browserSaveTargets');

        let caught: unknown;
        try {
            await savePdfAsFromWorkingCopy(
                workingRef,
                {stagedOutput},
                {expectedDocumentRevisionToken: revision.token},
                {
                    kind: 'finalized',
                    sourceRef,
                    signal: new AbortController().signal,
                    target: {canceled: false, fileName: 'saved-copy.pdf', handle},
                },
            );
        } catch (error) {
            caught = error;
        }
        expect(writable.close).toHaveBeenCalledOnce();
        expect(caught).toBeInstanceOf(BrowserFileWriteOutcomeError);
        expect(caught).toMatchObject({
            externalWriteCommitted: true,
            message: expect.stringContaining(
                'Saved copy "saved-copy.pdf" was written, but browser document adoption failed: OPFS adoption failed',
            ),
        });
    });

    it('lets Optimize Save Copy finish downloading after its staged file is removed', async () => {
        let removed = false;
        // Slices of an OPFS File keep reading the same file until it is removed.
        class StagedFileBlob extends Blob {
            public override slice(start?: number, end?: number, type?: string): Blob {
                return new StagedFileBlob([super.slice(start, end)], type === undefined ? {} : {type});
            }

            public override async arrayBuffer() {
                if (removed) {
                    throw new DOMException('The staged file was removed', 'NotReadableError');
                }
                return super.arrayBuffer();
            }
        }
        const bytes = new TextEncoder().encode('%PDF-1.7\noptimized candidate\n%%EOF\n');
        const stagedBlob = new StagedFileBlob([bytes]);
        const stagedOutput = await stagedOptimizeOutput(stagedBlob, bytes);
        const adoptedRef = requireDocumentRef('browser://documents/adopted/saved-copy.pdf');
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(adoptedRef);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        const remove = vi.spyOn(browserDocumentStore, 'remove').mockImplementation(async () => {
            removed = true;
        });
        const anchor = {click: vi.fn(), remove: vi.fn(), style: {}, download: ''};
        vi.stubGlobal('document', {createElement: () => anchor, body: {append: vi.fn()}});
        vi.stubGlobal('window', {setTimeout: vi.fn()});
        const objectUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:optimized-download');

        const {savePdfAsFromWorkingCopy} = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(
            savePdfAsFromWorkingCopy(
                workingRef,
                {stagedOutput, forbidOverwriteOriginal: true},
                {expectedDocumentRevisionToken: revision.token},
                {
                    kind: 'finalized',
                    sourceRef,
                    signal: new AbortController().signal,
                    target: {canceled: false, fileName: 'saved-copy.pdf', handle: null},
                },
            ),
        ).resolves.toBe(adoptedRef);
        expect(anchor.click).toHaveBeenCalledOnce();
        expect(anchor.download).toBe('saved-copy.pdf');
        expect(objectUrl).toHaveBeenCalledOnce();

        // Optimize removes the candidate after Save As returns; the browser reads the URL afterwards.
        await browserDocumentStore.remove(stagedOutput.path);
        expect(remove).toHaveBeenCalledExactlyOnceWith(stagedOutput.path);
        await expect(stagedBlob.arrayBuffer()).rejects.toMatchObject({name: 'NotReadableError'});
        const downloaded = objectUrl.mock.calls[0]![0];
        assert(downloaded instanceof Blob);
        expect(new Uint8Array(await downloaded.arrayBuffer())).toEqual(bytes);
    });
});
