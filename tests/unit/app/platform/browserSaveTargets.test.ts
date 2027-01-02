import { createHash } from 'node:crypto';
import assert from 'node:assert/strict';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SavePublicationError } from '@document-store/documentDirectory';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { createBrowserStoreStagedArtifact, sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { BrowserFileWriteOutcomeError } from '@app/platform/browser-api/browserFilePickerAdapter';
import { cast } from '@tests/helpers/cast';

const engineRun = vi.hoisted(() => vi.fn());

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

function buildMinimalPdfBlob(options: { extraTrailerEntries?: string; padCommentBytes?: number } = {}) {
    const parts: string[] = ['%PDF-1.4\n'];
    if (options.padCommentBytes && options.padCommentBytes > 0) {
        parts.push(`%${'x'.repeat(options.padCommentBytes)}\n`);
    }
    const offsets: number[] = [];
    const pushObj = (body: string) => {
        offsets.push(parts.join('').length);
        parts.push(body);
    };
    pushObj('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
    pushObj('2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n');
    const xrefOffset = parts.join('').length;
    parts.push('xref\n0 3\n0000000000 65535 f \n');
    for (const off of offsets) {
        parts.push(`${String(off).padStart(10, '0')} 00000 n \n`);
    }
    parts.push(`trailer\n<< /Size 3 /Root 1 0 R ${options.extraTrailerEntries ?? ''}>>\nstartxref\n${xrefOffset}\n%%EOF\n`);
    return new Blob([new TextEncoder().encode(parts.join(''))], { type: 'application/pdf' });
}

describe('finishBrowserPdfCandidate', () => {
    const source = buildMinimalPdfBlob({ padCommentBytes: 64 });
    beforeEach(() => {
        engineRun.mockReset();
    });
    it('keeps a smaller rewrite only after checking it and leaves the input intact', async () => {
        const candidate = buildMinimalPdfBlob();
        expect(candidate.size).toBeLessThan(source.size);
        const originalText = await source.text();
        engineRun.mockResolvedValueOnce({ output: candidate }).mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } });
        const { finishBrowserPdfCandidate } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(finishBrowserPdfCandidate(source, { fileName: 'kept.pdf' })).resolves.toBe(candidate);
        expect(await source.text()).toBe(originalText);
        expect(engineRun).toHaveBeenLastCalledWith({ kind: 'pdf-structure', options: { kind: 'check' } }, [candidate], expect.any(Object));
    });

    it('skips lossless rewrite without invoking the engine when the PDF carries a private trailer key', async () => {
        const privateTrailerPdf = buildMinimalPdfBlob({ extraTrailerEntries: '/PrivateAppKey (preserve-me) ', padCommentBytes: 64 });
        const { finishBrowserPdfCandidate } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(finishBrowserPdfCandidate(privateTrailerPdf, { fileName: 'private.pdf' })).resolves.toBeNull();
        expect(engineRun).not.toHaveBeenCalled();
    });

    it.each([
        ['an equal-size rewrite', source],
        ['a larger rewrite', buildMinimalPdfBlob({ padCommentBytes: 128 })],
        ['an empty rewrite', new Blob()],
        ['no rewrite output', null],
        ['a rewrite that throws', new Error('engine ran out of memory')],
        ['a candidate that fails its full check', buildMinimalPdfBlob()],
    ] as const)('retains the input after %s', async (_label, output) => {
        if (output instanceof Error) {
            engineRun.mockRejectedValueOnce(output);
        } else {
            engineRun.mockResolvedValueOnce({ output }).mockRejectedValueOnce(new Error('damaged'));
        }
        const { finishBrowserPdfCandidate } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(finishBrowserPdfCandidate(source, { fileName: 'kept.pdf' })).resolves.toBeNull();
    });

    it('throws an abort instead of retaining the input', async () => {
        const controller = new AbortController();
        engineRun.mockImplementation(async () => {
            controller.abort(new DOMException('Optimize was canceled', 'AbortError'));
            throw new Error('engine stopped');
        });
        const { finishBrowserPdfCandidate } = await import('@app/platform/browser-api/browserSaveTargets');

        await expect(
            finishBrowserPdfCandidate(source, {
                fileName: 'kept.pdf',
                signal: controller.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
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
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({ saveName: 'paper.pdf', saveKind: 'pdf', saveHandle: null });
        vi.spyOn(browserDocumentStore, 'getDocumentRevision').mockResolvedValue(stagedRevision);
        vi.spyOn(browserDocumentStore, 'readableBlob').mockResolvedValue(blob);
        vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({ size: bytes.byteLength, modifiedAt: 1 });
        return createBrowserStoreStagedArtifact(browserDocumentStore, ref, {
            leaseId: 'lease-1',
            sha256: await sha256Hex(bytes),
            validations: {
                structureCheck: true,
                structureResult: { isValid: true, tool: 'native', errors: [], warnings: [] },
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
        });
    }

    beforeEach(() => {
        engineRun.mockReset();
        engineRun.mockImplementation(async (job: { kind: string }, inputs: readonly Blob[]) => {
            if (job.kind === 'fingerprint') {
                const bytes = new Uint8Array(await inputs[0]!.arrayBuffer());
                return {
                    output: null,
                    report: {
                        bytes: bytes.byteLength,
                        sha256: createHash('sha256').update(bytes).digest('hex'),
                    },
                };
            }
            return { output: null, report: { pageCount: 1, warnings: [] } };
        });
    });

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('returns ok=true with externalWriteCommitted=true and refresh-failed warning when manifest acknowledgement fails after publish', async () => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockResolvedValue({
            status: 'saved',
            revision: { id: 2, file: 'r2.pdf', length: 12, witness: 'content-v2:published' },
            externalWriteCommitted: true,
            acknowledgmentError: new Error('OPFS manifest ack failed'),
            pendingPublish: { destination: 'download:paper.pdf', witness: 'content-v2:published' },
        });
        const { saveWorkingBytesToSourceStructured } = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token });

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

    it.each([
        [
            'SavePublicationError(null)',
            new SavePublicationError(new Error('handle close outcome unknown'), {
                externalWriteCommitted: null,
                pendingPublish: { destination: 'handle:doc', witness: 'content-v2:staged' },
            }),
        ],
        ['BrowserFileWriteOutcomeError(null)', new BrowserFileWriteOutcomeError(new Error('close failed without abort'), null)],
    ])('preserves externalWriteCommitted=null on unverified write (%s)', async (_label, thrown) => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockRejectedValue(thrown);
        const { saveWorkingBytesToSourceStructured } = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token });

        expect(result).toEqual({
            ok: false,
            reason: 'write-failed',
            message: thrown.message,
            cause: thrown,
            externalWriteCommitted: null,
            validation: null,
        });
    });

    it('preserves externalWriteCommitted=false when publish fails before staging', async () => {
        stubDownloadBackedWorkingEntry();
        const rejected = new SavePublicationError(new Error('permission denied before write'), { externalWriteCommitted: false });
        vi.spyOn(browserDocumentStore, 'save').mockRejectedValue(rejected);
        const { saveWorkingBytesToSourceStructured } = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token });

        expect(result).toEqual({
            ok: false,
            reason: 'write-failed',
            message: 'permission denied before write',
            cause: rejected,
            externalWriteCommitted: false,
            validation: null,
        });
    });

    it('reports the existing original-changed conflict message when Save detects external modification', async () => {
        stubDownloadBackedWorkingEntry();
        vi.spyOn(browserDocumentStore, 'save').mockResolvedValue({ status: 'conflict' });
        const { saveWorkingBytesToSourceStructured } = await import('@app/platform/browser-api/browserSaveTargets');

        const result = await saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token });

        expect(result).toEqual({
            ok: false,
            reason: 'original-changed',
            message: expect.stringMatching(/changed outside|Save As/iu),
            cause: expect.any(Error),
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
        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');

        let caught: unknown;
        try {
            await savePdfAsFromWorkingCopy(
                workingRef,
                { stagedOutput },
                { expectedDocumentRevisionToken: revision.token },
                {
                    kind: 'finalized',
                    sourceRef,
                    signal: new AbortController().signal,
                    target: { canceled: false, fileName: 'saved-copy.pdf', handle },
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
                return new StagedFileBlob([super.slice(start, end)], type === undefined ? {} : { type });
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
        const anchor = { click: vi.fn(), remove: vi.fn(), style: {}, download: '' };
        vi.stubGlobal('document', { createElement: () => anchor, body: { append: vi.fn() } });
        vi.stubGlobal('window', { setTimeout: vi.fn() });
        const objectUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:optimized-download');

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(
            savePdfAsFromWorkingCopy(
                workingRef,
                { stagedOutput, forbidOverwriteOriginal: true },
                { expectedDocumentRevisionToken: revision.token },
                {
                    kind: 'finalized',
                    sourceRef,
                    signal: new AbortController().signal,
                    target: { canceled: false, fileName: 'saved-copy.pdf', handle: null },
                },
            ),
        ).resolves.toBe(adoptedRef);
        expect(anchor.click).toHaveBeenCalledOnce();
        expect(anchor.download).toBe('saved-copy.pdf');
        expect(objectUrl).toHaveBeenCalledOnce();

        // Optimize removes the candidate after Save As returns; the browser reads the URL afterwards.
        await browserDocumentStore.remove(stagedOutput.path);
        expect(remove).toHaveBeenCalledExactlyOnceWith(stagedOutput.path);
        await expect(stagedBlob.arrayBuffer()).rejects.toMatchObject({ name: 'NotReadableError' });
        const downloaded = objectUrl.mock.calls[0]![0];
        assert(downloaded instanceof Blob);
        expect(new Uint8Array(await downloaded.arrayBuffer())).toEqual(bytes);
    });

    it('validates Save As below the engine cutoff with the captured Blob without calling input.arrayBuffer()', async () => {
        const bytes = new TextEncoder().encode('%PDF-1.7\n% blob-backed save as\n%%EOF\n');
        const inputBlob = new Blob([bytes], { type: 'application/pdf' });
        const arrayBufferSpy = vi.spyOn(inputBlob, 'arrayBuffer').mockImplementation(() => {
            throw new Error('Save As validation must not materialize the full Blob via arrayBuffer()');
        });
        const writtenChunks: unknown[] = [];
        const writable = {
            write: vi.fn(async (chunk: unknown) => {
                writtenChunks.push(chunk);
            }),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        };
        const targetHandle = cast<FileSystemFileHandle>({
            name: 'copy.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => writable),
            isSameEntry: vi.fn(async () => false),
        });
        const adoptedRef = requireDocumentRef('browser://documents/adopted-copy/copy.pdf');
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => targetHandle) });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({ saveName: 'paper.pdf', saveKind: 'pdf', saveHandle: null });
        vi.spyOn(browserDocumentStore, 'getSourceRef').mockResolvedValue(sourceRef);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob: inputBlob,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-1'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'paper.pdf',
                saveHandle: null,
                doc: { state: () => ({ current: { id: 1 }, destination: null, baseline: null }) },
            }),
        );
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(adoptedRef);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        engineRun.mockReset();
        engineRun.mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                return {
                    output: null,
                    report: {
                        pageCount: 1,
                        bytes: 0,
                        appended: false,
                        data: {
                            isSigned: true,
                            isEncrypted: false,
                            isTagged: false,
                            hasAcroForm: true,
                            hasXfa: false,
                            hasAcroFormFields: null,
                            needsRendering: null,
                            pdfaLevel: null,
                            pdfaMetadataReason: 'absent',
                        },
                    },
                };
            }
            return {
                report: { pageCount: 1, warnings: [] },
                output: null,
            };
        });

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(
            savePdfAsFromWorkingCopy(workingRef, { optimizeLossless: true }, { expectedDocumentRevisionToken: revision.token }),
        ).resolves.toBe(adoptedRef);

        expect(arrayBufferSpy).not.toHaveBeenCalled();
        expect(engineRun.mock.calls.map(([job, inputs]) => [job, inputs])).toEqual([
            [{ kind: 'pdf-structure', options: { kind: 'check' } }, [inputBlob]],
            [{ kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } }, [inputBlob]],
        ]);
        expect(writtenChunks).toEqual([inputBlob]);
    });

    it('refreshes a stale working-copy OPFS File snapshot on NotReadableError during Save As validation and write', async () => {
        const bytes = new TextEncoder().encode('%PDF-1.7\n% scan cleanup output\n%%EOF\n');
        const staleBlob = new Blob([bytes], { type: 'application/pdf' });
        const freshBlob = new Blob([bytes], { type: 'application/pdf' });
        const instance = Symbol('scan-cleanup-instance');
        const writtenChunks: unknown[] = [];
        const writable = {
            write: vi.fn(async (chunk: unknown) => {
                writtenChunks.push(chunk);
            }),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        };
        const targetHandle = cast<FileSystemFileHandle>({
            name: 'scan_cleaned.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => writable),
            isSameEntry: vi.fn(async () => false),
        });
        const adoptedRef = requireDocumentRef('browser://documents/adopted-clean/scan_cleaned.pdf');
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => targetHandle) });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'scan_cleaned.pdf',
            saveKind: 'pdf',
            saveHandle: null,
        });
        vi.spyOn(browserDocumentStore, 'getSourceRef').mockResolvedValue(sourceRef);
        const readableRevisionSpy = vi
            .spyOn(browserDocumentStore, 'readableRevision')
            .mockResolvedValueOnce({ blob: staleBlob, token: revision.token, byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token: revision.token, byteRevision: 1, instance });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'scan_cleaned.pdf',
                saveHandle: null,
                doc: { state: () => ({ current: { id: 1 }, destination: null, baseline: null }) },
            }),
        );
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(adoptedRef);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        engineRun.mockReset();
        engineRun.mockImplementation(async (_job, [blob]: Blob[]) => {
            if (blob === staleBlob) {
                throw new DOMException('OPFS file handle expired', 'NotReadableError');
            }
            return {
                report: { pageCount: 1, warnings: [] },
                output: null,
            };
        });

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).resolves.toBe(
            adoptedRef,
        );

        expect(readableRevisionSpy).toHaveBeenCalledTimes(2);
        expect(engineRun).toHaveBeenCalledTimes(2);
        expect(writtenChunks).toEqual([freshBlob]);
    });

    it('stages an independent snapshot before createWritable() on same-handle Save As overwrite and keeps conflict checks', async () => {
        const bytes = new TextEncoder().encode('%PDF-1.7\n% same handle\n%%EOF\n');
        let generation = 0;
        const makeHandleFile = (gen: number, lastModified: number) => {
            const file = new File([bytes], 'same.pdf', { type: 'application/pdf', lastModified });
            const origSlice = file.slice.bind(file);
            vi.spyOn(file, 'arrayBuffer').mockImplementation(async () => {
                throw new Error('Validation must not call full File.arrayBuffer()');
            });
            vi.spyOn(file, 'slice').mockImplementation((start?: number, end?: number, contentType?: string) => {
                if (gen !== generation) {
                    throw new DOMException('Invalidated file snapshot', 'NotReadableError');
                }
                return origSlice(start, end, contentType);
            });
            return file;
        };

        let diskModifiedAt = 1000;
        const initialFile = makeHandleFile(0, diskModifiedAt);
        const writtenChunks: unknown[] = [];
        const writable = {
            write: vi.fn(async (chunk: unknown) => {
                writtenChunks.push(chunk);
            }),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        };
        const sameHandle = cast<FileSystemFileHandle>({
            name: 'same.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            isSameEntry: vi.fn(async (other: FileSystemFileHandle) => other === sameHandle),
            getFile: vi.fn(async () => makeHandleFile(generation, diskModifiedAt)),
            createWritable: vi.fn(async () => {
                // Opening createWritable invalidates earlier File snapshots on the same OS handle.
                generation += 1;
                return writable;
            }),
        });
        const stagedSelfRef = requireDocumentRef('browser://documents/transient-self/same.pdf');
        const stagedSelfBlob = new Blob([bytes], { type: 'application/pdf' });
        const adoptedRef = requireDocumentRef('browser://documents/adopted-same/same.pdf');
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => sameHandle) });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'same.pdf',
            saveKind: 'pdf',
            saveHandle: sameHandle,
        });
        vi.spyOn(browserDocumentStore, 'getSourceRef').mockResolvedValue(sourceRef);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob: initialFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-1'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'same.pdf',
                saveHandle: sameHandle,
                doc: { state: () => ({ current: null, destination: null, baseline: null }) },
            }),
        );
        const createStoredSpy = vi
            .spyOn(browserDocumentStore, 'createStoredDocument')
            .mockResolvedValueOnce(stagedSelfRef)
            .mockResolvedValueOnce(adoptedRef);
        vi.spyOn(browserDocumentStore, 'readableBlob').mockResolvedValue(stagedSelfBlob);
        const removeSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        engineRun.mockReset();
        engineRun.mockResolvedValue({
            report: { pageCount: 1, warnings: [] },
            output: null,
        });

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).resolves.toBe(
            adoptedRef,
        );

        // Staged an independent copy before createWritable(), wrote that independent snapshot, and removed it afterward.
        expect(createStoredSpy).toHaveBeenNthCalledWith(
            1,
            'same.pdf',
            initialFile,
            expect.objectContaining({ kind: 'output', retention: 'transient' }),
        );
        expect(writtenChunks).toEqual([stagedSelfBlob]);
        expect(removeSpy).toHaveBeenCalledWith(stagedSelfRef);

        // Conflict check: if the same handle changed externally before publish, Save As refuses without writing.
        generation = 0;
        const freshInitialFile = makeHandleFile(0, diskModifiedAt);
        diskModifiedAt = 2000;
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValueOnce({
            blob: freshInitialFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-1'),
        });
        createStoredSpy.mockResolvedValueOnce(stagedSelfRef);
        (sameHandle.createWritable as ReturnType<typeof vi.fn>).mockClear();

        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).rejects.toThrow();
        expect(sameHandle.createWritable).not.toHaveBeenCalled();

        // Same-size and same-mtime external edit must be rejected even when baseline is metadata-only (freshly opened handle).
        const { fileFact } = await import('@app/platform/browser/browserPublication');
        const originalBytes = new TextEncoder().encode('%PDF-1.7\n% ORIG-111\n%%EOF\n');
        const editedSameSizeBytes = new TextEncoder().encode('%PDF-1.7\n% EDIT-222\n%%EOF\n');
        expect(editedSameSizeBytes.byteLength).toBe(originalBytes.byteLength);
        const baselineFile = new File([originalBytes], 'same.pdf', { type: 'application/pdf', lastModified: 3000 });
        const metadataOnlyBaseline = fileFact(baselineFile);
        const externalEditedFile = new File([editedSameSizeBytes], 'same.pdf', { type: 'application/pdf', lastModified: 3000 });

        (sameHandle.getFile as ReturnType<typeof vi.fn>).mockResolvedValueOnce(externalEditedFile);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValueOnce({
            blob: baselineFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-2'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValueOnce(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'same.pdf',
                saveHandle: sameHandle,
                doc: { state: () => ({ current: null, destination: null, baseline: metadataOnlyBaseline }) },
            }),
        );
        createStoredSpy.mockResolvedValueOnce(stagedSelfRef);
        (sameHandle.createWritable as ReturnType<typeof vi.fn>).mockClear();

        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).rejects.toThrow();
        expect(sameHandle.createWritable).not.toHaveBeenCalled();

        // When OPFS transient staging rejects with QuotaExceededError, same-handle Save As falls back to a single owned Uint8Array without readableBlob.
        const fallbackFile = new File([originalBytes], 'same.pdf', { type: 'application/pdf', lastModified: 4000 });
        (sameHandle.getFile as ReturnType<typeof vi.fn>).mockResolvedValueOnce(fallbackFile);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValueOnce({
            blob: fallbackFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-3'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValueOnce(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'same.pdf',
                saveHandle: sameHandle,
                doc: { state: () => ({ current: null, destination: null, baseline: fileFact(fallbackFile) }) },
            }),
        );
        const readableBlobSpy = vi.spyOn(browserDocumentStore, 'readableBlob');
        readableBlobSpy.mockClear();
        writtenChunks.length = 0;
        createStoredSpy
            .mockRejectedValueOnce(new DOMException('OPFS unavailable', 'NS_ERROR_DOM_QUOTA_REACHED'))
            .mockResolvedValueOnce(adoptedRef);

        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).resolves.toBe(
            adoptedRef,
        );
        expect(readableBlobSpy).not.toHaveBeenCalled();
        expect(writtenChunks).toHaveLength(1);
        expect(writtenChunks[0]).toBeInstanceOf(ArrayBuffer);
        expect(Array.from(new Uint8Array(writtenChunks[0] as ArrayBuffer))).toEqual(Array.from(originalBytes));

        // Symmetric same-entry fallback: when pickedHandle.isSameEntry throws, backingHandle.isSameEntry still triggers self-copy staging.
        const pickedAlias = cast<FileSystemFileHandle>({
            name: 'same.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            isSameEntry: vi.fn(async () => {
                throw new Error('isSameEntry unsupported on picked wrapper');
            }),
            getFile: vi.fn(async () => fallbackFile),
            createWritable: vi.fn(async () => writable),
        });
        (sameHandle.isSameEntry as ReturnType<typeof vi.fn>).mockImplementationOnce(
            async (other: FileSystemFileHandle) => other === pickedAlias,
        );
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => pickedAlias) });
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValueOnce({
            blob: fallbackFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-3b'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValueOnce(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'same.pdf',
                saveHandle: sameHandle,
                doc: { state: () => ({ current: null, destination: null, baseline: fileFact(fallbackFile) }) },
            }),
        );
        createStoredSpy.mockClear();
        createStoredSpy.mockResolvedValueOnce(stagedSelfRef).mockResolvedValueOnce(adoptedRef);
        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).resolves.toBe(
            adoptedRef,
        );
        expect(createStoredSpy).toHaveBeenNthCalledWith(
            1,
            'same.pdf',
            fallbackFile,
            expect.objectContaining({ kind: 'output', retention: 'transient' }),
        );
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => sameHandle) });
        const { toBrowserPageOpsFailure } = await import('@app/platform/browser-api/browserPdfOperation');
        expect(toBrowserPageOpsFailure(new DOMException('full', 'NS_ERROR_DOM_QUOTA_REACHED'))).toBeNull();

        // When the captured File throws NotReadableError and the baseline carries a content-v2 witness,
        // same-handle Save As must reject a same-size/same-mtime external replacement.
        class UnreadableFile extends File {
            public override slice(start?: number, end?: number, type?: string): Blob {
                const sliced = super.slice(start, end, type);
                return Object.assign(sliced, {
                    arrayBuffer: () => Promise.reject(new DOMException('File became unreadable', 'NotReadableError')),
                });
            }
        }
        const { contentWitness } = await import('@document-store/contentWitness');
        const originalContentWitness = await contentWitness(originalBytes.byteLength, async (offset, length) =>
            originalBytes.subarray(offset, offset + length),
        );
        const unreadableBaselineFile = new UnreadableFile([originalBytes], 'same.pdf', {
            type: 'application/pdf',
            lastModified: 3000,
        });
        (sameHandle.getFile as ReturnType<typeof vi.fn>).mockResolvedValueOnce(externalEditedFile);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValueOnce({
            blob: unreadableBaselineFile,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('instance-4'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValueOnce(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'same.pdf',
                saveHandle: sameHandle,
                doc: {
                    state: () => ({
                        current: null,
                        destination: null,
                        baseline: `${fileFact(unreadableBaselineFile)} ${originalContentWitness}`,
                    }),
                },
            }),
        );
        (sameHandle.createWritable as ReturnType<typeof vi.fn>).mockClear();

        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).rejects.toThrow();
        expect(sameHandle.createWritable).not.toHaveBeenCalled();
    });

    it('preserves private trailer keys on Save As with optimizeLossless by skipping lossless-rewrite', async () => {
        const privateBlob = buildMinimalPdfBlob({ extraTrailerEntries: '/CustomArchiveKey (keep-intact) ', padCommentBytes: 64 });
        const privateBytes = new Uint8Array(await privateBlob.arrayBuffer());
        const adoptedRef = requireDocumentRef('browser://documents/private-saved/document.pdf');
        const writtenChunks: unknown[] = [];
        const saveHandle = cast<FileSystemFileHandle>({
            name: 'private-saved.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => ({
                write: vi.fn(async (chunk: unknown) => {
                    writtenChunks.push(chunk);
                }),
                close: vi.fn(async () => undefined),
                abort: vi.fn(async () => undefined),
            })),
        });
        vi.stubGlobal('window', {
            showSaveFilePicker: vi.fn(async () => saveHandle),
        });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'private.pdf',
            saveKind: 'pdf',
            saveHandle: null,
        });
        vi.spyOn(browserDocumentStore, 'getDocumentRevision').mockResolvedValue(revision);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob: privateBlob,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('private-instance'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'private.pdf',
                saveHandle: null,
                doc: { state: () => ({ current: { id: 1 }, destination: null, baseline: null }) },
            }),
        );
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(adoptedRef);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);

        engineRun.mockReset();
        engineRun.mockImplementation(async (job: { kind: string; options?: { operation?: string; kind?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                return {
                    output: null,
                    report: {
                        pageCount: 1,
                        bytes: 0,
                        appended: false,
                        data: {
                            isSigned: false,
                            isEncrypted: false,
                            isTagged: false,
                            hasAcroForm: false,
                            hasXfa: false,
                            hasAcroFormFields: false,
                            needsRendering: false,
                            pdfaLevel: null,
                            pdfaMetadataReason: 'absent',
                        },
                    },
                };
            }
            if (job.kind === 'pdf-structure' && job.options?.kind === 'lossless-rewrite') {
                return { output: buildMinimalPdfBlob(), report: { pageCount: 1, warnings: [] } };
            }
            return { output: null, report: { pageCount: 1, warnings: [] } };
        });

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(
            savePdfAsFromWorkingCopy(workingRef, { optimizeLossless: true }, { expectedDocumentRevisionToken: revision.token }),
        ).resolves.toBe(adoptedRef);

        const calledKinds = engineRun.mock.calls.map(([job]) => (job as { options?: { kind?: string } })?.options?.kind);
        expect(calledKinds).not.toContain('lossless-rewrite');
        expect(writtenChunks).toHaveLength(1);
        const writtenChunk = writtenChunks[0];
        const writtenBytes =
            writtenChunk instanceof Blob ? new Uint8Array(await writtenChunk.arrayBuffer()) : new Uint8Array(writtenChunk as ArrayBuffer);
        const writtenText = new TextDecoder('latin1').decode(writtenBytes);
        expect(writtenText).toContain('/CustomArchiveKey (keep-intact)');
        expect(writtenBytes.byteLength).toBe(privateBytes.byteLength);
    });

    it('does not auto-optimize large (>= 64 MiB) PDFs on Save As unless optimizeLossless is requested', async () => {
        const largeBlob = buildMinimalPdfBlob({ padCommentBytes: 64 });
        Object.defineProperty(largeBlob, 'size', { value: 70 * 1024 * 1024 });
        const adoptedRef = requireDocumentRef('browser://documents/large-saved/book.pdf');
        const writtenChunks: unknown[] = [];
        const saveHandle = cast<FileSystemFileHandle>({
            name: 'book-copy.pdf',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => ({
                write: vi.fn(async (chunk: unknown) => {
                    writtenChunks.push(chunk);
                }),
                close: vi.fn(async () => undefined),
                abort: vi.fn(async () => undefined),
            })),
        });
        vi.stubGlobal('window', { showSaveFilePicker: vi.fn(async () => saveHandle) });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'book.pdf',
            saveKind: 'pdf',
            saveHandle: null,
        });
        vi.spyOn(browserDocumentStore, 'getDocumentRevision').mockResolvedValue(revision);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob: largeBlob,
            token: revision.token,
            byteRevision: undefined,
            instance: Symbol('large-instance'),
        });
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'book.pdf',
                saveHandle: null,
                doc: { state: () => ({ current: { id: 1 }, destination: null, baseline: null }) },
            }),
        );
        vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(adoptedRef);
        vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);

        engineRun.mockReset().mockResolvedValue({ output: null, report: { pageCount: 1, warnings: [] } });

        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(savePdfAsFromWorkingCopy(workingRef, undefined, { expectedDocumentRevisionToken: revision.token })).resolves.toBe(
            adoptedRef,
        );

        expect(engineRun.mock.calls.map(([job]) => job)).toEqual([{ kind: 'pdf-structure', options: { kind: 'check' } }]);
        expect(writtenChunks).toEqual([largeBlob]);
    });

    it('reports missing original and storage quota errors clearly from saveWorkingBytesToSourceStructured', async () => {
        const missingHandle = cast<FileSystemFileHandle>({
            name: 'deleted.pdf',
            queryPermission: vi.fn(async () => {
                throw new DOMException('A requested file or directory could not be found.', 'NotFoundError');
            }),
        });
        const { rememberFileHandle } = await import('@app/platform/browser/browserPublication');
        const { browserPublication } = await import('@app/platform/browser/browserPublication');
        const vanishedHandle = cast<FileSystemFileHandle>({
            name: 'vanished.pdf',
            getFile: vi.fn(async () => {
                throw new DOMException('A requested file or directory could not be found.', 'NotFoundError');
            }),
        });
        rememberFileHandle('vanished-publish-key', vanishedHandle);
        await expect(
            browserPublication.publish(
                'handle:vanished-publish-key',
                cast({ file: {}, length: 10, witness: 'content-v2:abc' }),
                'file-v1:10:1 content-v2:abc',
                async () => undefined,
            ),
        ).rejects.toThrow('The original file cannot be read:');

        rememberFileHandle('missing-handle-key', missingHandle);
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'deleted.pdf',
                saveHandle: missingHandle,
                doc: { state: () => ({ current: { id: 1 }, destination: 'handle:missing-handle-key', baseline: 'file-v1:1:1' }) },
            }),
        );

        const { saveWorkingBytesToSourceStructured } = await import('@app/platform/browser-api/browserSaveTargets');
        await expect(
            saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token }),
        ).resolves.toMatchObject({
            ok: false,
            reason: 'write-failed',
            externalWriteCommitted: false,
            message: expect.stringContaining('The original file cannot be read:'),
        });

        const writableHandle = cast<FileSystemFileHandle>({
            name: 'quota.pdf',
            queryPermission: vi.fn(async () => 'granted'),
        });
        rememberFileHandle('quota-handle-key', writableHandle);
        vi.spyOn(browserDocumentStore, 'requireEntry').mockResolvedValue(
            cast({
                ref: workingRef,
                sourceRef,
                saveName: 'quota.pdf',
                saveHandle: writableHandle,
                doc: { state: () => ({ current: { id: 1 }, destination: 'handle:quota-handle-key', baseline: 'file-v1:1:1' }) },
            }),
        );
        const quotaError = new DOMException('The quota has been exceeded.', 'QuotaExceededError');
        vi.spyOn(browserDocumentStore, 'save').mockRejectedValue(quotaError);

        await expect(
            saveWorkingBytesToSourceStructured(workingRef, { expectedDocumentRevisionToken: revision.token }),
        ).resolves.toMatchObject({
            ok: false,
            reason: 'write-failed',
            externalWriteCommitted: false,
            message: 'The quota has been exceeded.',
            cause: quotaError,
        });
    });
});
