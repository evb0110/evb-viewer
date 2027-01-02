import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';
import { cast } from '@tests/helpers/cast';
import {
    createFileSystemFileHandle,
    FakeIndexedDbFactory,
    FakeLockManager,
    MemoryStorage,
} from '@tests/unit/app/platform/browserPlatformTestDoubles';

const state = vi.hoisted(() => ({
    fileCapability: null as unknown,
    engine: vi.fn(),
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: (...args: unknown[]) => state.engine(...args),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentFilesCapability: () => state.fileCapability,
    getDocumentWorkingCopyCapability: () => state.fileCapability,
    getDocumentPdfCapability: () => state.fileCapability,
    shouldRefreshWorkingCopyAfterSaveAs: (
        savedPath: TDocumentRef | null | undefined,
        previousWorkingPath: TDocumentRef | null | undefined,
    ) => Boolean(savedPath && previousWorkingPath && savedPath !== previousWorkingPath),
}));

interface IMutableDiskFile {
    bytes: Uint8Array;
    lastModified: number;
    writeCount: number;
    handle: FileSystemFileHandle;
    toFile: () => File;
}

function createDiskFile(name: string, initialBytes: Uint8Array): IMutableDiskFile {
    const disk: IMutableDiskFile = {
        bytes: initialBytes.slice(),
        lastModified: 1_000,
        writeCount: 0,
        handle: cast<FileSystemFileHandle>(null),
        toFile: () => new File([disk.bytes], name, { type: 'application/pdf', lastModified: disk.lastModified }),
    };
    const handle = cast<FileSystemFileHandle>(
        Object.assign(
            createFileSystemFileHandle({
                name,
                getFile: async () => disk.toFile(),
                isSameEntry: async (other) => other === handle,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: vi.fn(async () => {
                    const chunks: Uint8Array[] = [];
                    return {
                        write: async (chunk: unknown) => {
                            if (chunk instanceof Blob) {
                                chunks.push(new Uint8Array(await chunk.arrayBuffer()));
                            } else if (chunk instanceof ArrayBuffer) {
                                chunks.push(new Uint8Array(chunk.slice(0)));
                            } else if (chunk instanceof Uint8Array) {
                                chunks.push(chunk.slice());
                            } else if (ArrayBuffer.isView(chunk)) {
                                chunks.push(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength).slice());
                            } else {
                                throw new TypeError(`Unexpected writable chunk: ${String(chunk)}`);
                            }
                        },
                        close: async () => {
                            const total = chunks.reduce((sum, part) => sum + part.byteLength, 0);
                            const merged = new Uint8Array(total);
                            let offset = 0;
                            for (const part of chunks) {
                                merged.set(part, offset);
                                offset += part.byteLength;
                            }
                            disk.bytes = merged;
                            disk.lastModified += 1_000;
                            disk.writeCount += 1;
                        },
                        abort: async () => undefined,
                    };
                }),
            },
        ),
    );
    disk.handle = handle;
    return disk;
}

async function makePdfBytes(pageCount: number, marker?: string): Promise<Uint8Array> {
    const doc = await PDFDocument.create();
    for (let i = 0; i < pageCount; i += 1) {
        doc.addPage([200, 300]);
    }
    const raw = new Uint8Array(await doc.save());
    if (!marker) {
        return raw;
    }
    const eofIndex = new TextDecoder('latin1').decode(raw).lastIndexOf('%%EOF');
    if (eofIndex === -1) {
        throw new Error('Expected %%EOF in generated PDF');
    }
    const comment = new TextEncoder().encode(`% ${marker}\n`);
    const out = new Uint8Array(raw.byteLength + comment.byteLength);
    out.set(raw.subarray(0, eofIndex), 0);
    out.set(comment, eofIndex);
    out.set(raw.subarray(eofIndex), eofIndex + comment.byteLength);
    return out;
}

function conformanceFacts(isSigned: boolean) {
    return {
        isSigned,
        isEncrypted: false,
        isTagged: false,
        hasAcroForm: isSigned,
        hasXfa: false,
        hasAcroFormFields: isSigned,
        needsRendering: false,
        pdfaLevel: null,
        pdfaMetadataReason: 'absent' as const,
    };
}

interface IEngineScenario {
    insertOutput?: Uint8Array;
    insertDisabledActions?: ReadonlyArray<{ input: number; action: string }>;
    deleteOutput?: Uint8Array;
    deleteDisabledActions?: ReadonlyArray<{ input: number; action: string }>;
    deleteDamagedAttachments?: readonly number[];
    repairedOutput?: Uint8Array;
}

function installEngineMock(scenario: IEngineScenario = {}) {
    state.engine.mockImplementation(
        async (job: { kind: string; options: { operation?: string; kind?: string } }, inputs: readonly Blob[]) => {
            const firstBytes = inputs[0] ? new Uint8Array(await inputs[0].arrayBuffer()) : new Uint8Array();
            const firstText = new TextDecoder('latin1').decode(firstBytes);
            if (job.kind === 'pdf-structure') {
                if (job.options.kind === 'conformance-repair' && scenario.repairedOutput) {
                    return {
                        output: new Blob([scenario.repairedOutput], { type: 'application/pdf' }),
                        report: { pageCount: 1, warnings: ['mended'], pagesMissing: firstText.includes('DAMAGED-MISSING-PAGES') },
                    };
                }
                return { report: { pageCount: 2, warnings: [] }, output: null };
            }
            const op = job.options.operation;
            if (op === 'decryptFile') {
                return {
                    output: null,
                    report: {
                        pageCount: 1,
                        bytes: firstBytes.byteLength,
                        appended: false,
                        data: {
                            format: PDF_DECRYPT_OUTCOME_FORMAT,
                            schemaVersion: PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
                            outcome: 'opened',
                            wasEncrypted: false,
                            revision: null,
                        },
                    },
                };
            }
            if (op === 'appendAdmission') {
                if (firstText.includes('DAMAGED-MISSING-PAGES')) {
                    return {
                        output: null,
                        report: {
                            pageCount: 1,
                            bytes: firstBytes.byteLength,
                            appended: false,
                            data: {
                                format: 'evb-pdf-append-admission',
                                schemaVersion: 1,
                                verdict: 'repairable',
                                repairKind: 'page-tree',
                                reason: 'damaged',
                            },
                        },
                    };
                }
                return {
                    output: null,
                    report: {
                        pageCount: 1,
                        bytes: firstBytes.byteLength,
                        appended: false,
                        data: {
                            format: 'evb-pdf-append-admission',
                            schemaVersion: 1,
                            verdict: 'appendable',
                            reason: null,
                        },
                    },
                };
            }
            if (op === 'repairPageTreeFile' && scenario.repairedOutput) {
                return {
                    output: new Blob([scenario.repairedOutput], { type: 'application/pdf' }),
                    report: { pageCount: 1, bytes: scenario.repairedOutput.byteLength, appended: false, data: {} },
                };
            }
            if (op === 'conformance') {
                return {
                    output: null,
                    report: {
                        pageCount: 1,
                        bytes: firstBytes.byteLength,
                        appended: false,
                        data: conformanceFacts(firstText.includes('SIGNED-ORIGINAL')),
                    },
                };
            }
            if (op === 'insertPages' && scenario.insertOutput) {
                return {
                    output: new Blob([scenario.insertOutput], { type: 'application/pdf' }),
                    report: {
                        pageCount: 2,
                        bytes: scenario.insertOutput.byteLength,
                        appended: false,
                        data: {
                            disabledActions: scenario.insertDisabledActions ?? [{ input: 0, action: 'signature' }],
                            damagedAttachments: [],
                        },
                    },
                };
            }
            if (op === 'deletePages' && scenario.deleteOutput) {
                return {
                    output: new Blob([scenario.deleteOutput], { type: 'application/pdf' }),
                    report: {
                        pageCount: 1,
                        bytes: scenario.deleteOutput.byteLength,
                        appended: false,
                        data: {
                            disabledActions: scenario.deleteDisabledActions ?? [],
                            damagedAttachments: scenario.deleteDamagedAttachments ?? [],
                        },
                    },
                };
            }
            throw new Error(`Unexpected engine job: ${JSON.stringify(job)}`);
        },
    );
}

async function loadBrowserFlowRuntime(
    root: string,
    indexedDb: FakeIndexedDbFactory,
    showSaveFilePicker: (options?: { suggestedName?: string }) => Promise<FileSystemFileHandle>,
) {
    vi.resetModules();
    vi.stubGlobal('window', {
        localStorage: new MemoryStorage(),
        showSaveFilePicker,
    });
    vi.stubGlobal('document', { cookie: '' });
    vi.stubGlobal('indexedDB', indexedDb);
    vi.stubGlobal('navigator', { locks: new FakeLockManager() });

    const [
        { browserDocumentStore },
        { browserPublication },
        { createMemoryStorePort },
        { createNodeStorePort },
        { createBrowserDocumentsFileCapability },
        { createBrowserPageOpsCapability },
        { openDocumentPaths },
        { claimBrowserWorkspaceCheckpoint },
        { createDocumentConformance },
        { createDocumentPersistence },
        { createDocumentSessionState },
        { createWorkspaceDocumentController },
        { createPdfSourceJob },
    ] = await Promise.all([
        import('@app/platform/browserDocumentStore'),
        import('@app/platform/browser/browserPublication'),
        import('@app/platform/browser/browserStorePort'),
        import('@document-store/nodeStorePort'),
        import('@app/platform/browser-api/createBrowserDocumentsFileCapability'),
        import('@app/platform/browser-api/createBrowserPageOpsCapability'),
        import('@app/platform/browser-api/browserWorkingCopyService'),
        import('@app/platform/browser/browserWorkspaceRecovery'),
        import('@app/modules/workspace-shell/composables/document-session/createDocumentConformance'),
        import('@app/modules/workspace-shell/composables/document-session/createDocumentPersistence'),
        import('@app/modules/workspace-shell/composables/document-session/documentSessionState'),
        import('@app/modules/workspace-shell/document-sessions/workspaceDocumentController'),
        import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot'),
    ]);

    const store = browserDocumentStore;
    const durableStore = { port: createNodeStorePort(root), publication: browserPublication };
    const memoryStore = { port: createMemoryStorePort(), publication: browserPublication };
    vi.spyOn(store, 'stores').mockResolvedValue({ durable: durableStore, memory: memoryStore });

    const fileCapability = createBrowserDocumentsFileCapability({
        clearSearchCaches: () => undefined,
    });
    state.fileCapability = fileCapability;

    const unused = async () => {
        throw new Error('Unexpected picker');
    };
    const pageOps = createBrowserPageOpsCapability({
        clearSearchCaches: () => undefined,
        openInputAccept: '.pdf',
        pickFiles: unused,
        buildOpenPdfPickerTypes: () => [],
        createCombinedPdfFromPaths: unused,
        pickSaveTarget: unused,
        saveBytesToPickerOrDownload: unused,
        writeBytesToHandle: unused,
        repairWorkingCopy: async () => false,
    });

    function createSession(
        workingPath: TDocumentRef,
        originalPath: TDocumentRef,
        documentRevision: IDocumentRevisionInfo,
        requiresSaveAsOnFirstSave = false,
    ) {
        const sessionState = createDocumentSessionState({
            document: createWorkspaceDocumentController({ tabId: 'tab-1' }),
            admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
        });
        sessionState.workingCopyPath.value = workingPath;
        sessionState.originalPath.value = originalPath;
        sessionState.documentRevisionInfo.value = documentRevision;
        sessionState.requiresSaveAsOnFirstSave.value = requiresSaveAsOnFirstSave;
        const conformance = createDocumentConformance(sessionState, {
            cancel: () => undefined,
            schedule: () => 1,
        });
        const persistence = createDocumentPersistence(sessionState, {
            refreshDocumentRevisionToken: async (path) => {
                sessionState.documentRevisionInfo.value = await store.getDocumentRevision(path);
                return true;
            },
            deferPdfConformanceProfile: () => undefined,
            captureHistoryCleanState: () => async () => undefined,
            readPdfStateFromPath: async (path) => {
                const bytes = await store.read(path);
                return { pdfData: bytes, pdfSrc: new Blob([bytes], { type: 'application/pdf' }) };
            },
            shouldForceSaveAsForWorkingCopy: conformance.shouldForceSaveAsForWorkingCopy,
            t: (key) => key,
            toPdfBlob: (snapshot) => new Blob([snapshot], { type: 'application/pdf' }),
        });
        return { sessionState, persistence };
    }

    async function simulateReload(nextPicker: (options?: { suggestedName?: string }) => Promise<FileSystemFileHandle>) {
        await Promise.all([...store.openEntries()].map((entry) => store.release(entry.ref)));
        for (const id of await durableStore.port.list('workspaces')) {
            await durableStore.port.remove(`workspaces/${id}`).catch(() => undefined);
        }
        return loadBrowserFlowRuntime(root, indexedDb, nextPicker);
    }

    return {
        store,
        durableStore,
        fileCapability,
        pageOps,
        openDocumentPaths,
        claimBrowserWorkspaceCheckpoint,
        createSession,
        simulateReload,
    };
}

afterEach(async () => {
    await new Promise((resolve) => setTimeout(resolve, 25));
    vi.unstubAllGlobals();
    vi.clearAllMocks();
});

describe('browser protected original reader flows', () => {
    it('routes plain Save to Save As and leaves the signed original byte-for-byte unchanged after inserting a page', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-flow-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const signedBytes = await makePdfBytes(1, 'SIGNED-ORIGINAL');
        const extraPageBytes = await makePdfBytes(1, 'EXTRA-PAGE');
        const mergedUnsignedBytes = await makePdfBytes(2, 'UNSIGNED-AFTER-INSERT');

        const originalDisk = createDiskFile('signed-contract.pdf', signedBytes);
        const copyDisk = createDiskFile('signed-contract-copy.pdf', new Uint8Array());
        const showSaveFilePicker = vi.fn(async () => copyDisk.handle);

        installEngineMock({ insertOutput: mergedUnsignedBytes });
        const runtime = await loadBrowserFlowRuntime(root, new FakeIndexedDbFactory(), showSaveFilePicker);

        const sourceRef = await runtime.store.registerFile(originalDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: originalDisk.handle,
        });
        const extraRef = await runtime.store.registerFile(new File([extraPageBytes], 'extra.pdf', { type: 'application/pdf' }), {
            kind: 'source',
            retention: 'transient',
            saveKind: 'pdf',
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        expect(opened?.kind).toBe('pdf');
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);

        const initialRev = await runtime.store.getDocumentRevision(workingPath);
        const inserted = await runtime.pageOps.insertFile(workingPath, 1, 1, [extraRef], undefined, {
            expectedDocumentRevisionToken: initialRev.token,
        });
        expect(inserted).toMatchObject({
            success: true,
            pageCount: 2,
            losses: ['pageOps.signatureRemoved'],
        });
        if (!inserted.success) {
            throw new Error('Expected insert success');
        }

        const { persistence } = runtime.createSession(
            workingPath,
            requireDocumentRef(opened.originalPath),
            inserted.documentRevision,
            opened.requiresSaveAsOnFirstSave === true,
        );
        const saved = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: inserted.documentRevision.token,
        });

        expect(saved.success).toBe(true);
        expect(saved.didSaveAs).toBe(true);
        expect(showSaveFilePicker).toHaveBeenCalledTimes(1);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(signedBytes);
        expect(copyDisk.writeCount).toBe(1);
        expect(copyDisk.bytes).toEqual(mergedUnsignedBytes);
    });

    it('keeps signed original protected across reload after inserting a page and leaves unsigned originals writable when inserting a signed PDF', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-reload-insert-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const signedBytes = await makePdfBytes(1, 'SIGNED-ORIGINAL');
        const extraBytes = await makePdfBytes(1, 'EXTRA-PAGE');
        const mergedUnsignedBytes = await makePdfBytes(2, 'UNSIGNED-AFTER-INSERT');
        const originalDisk = createDiskFile('signed-reload.pdf', signedBytes);
        const copyDisk = createDiskFile('signed-reload-copy.pdf', new Uint8Array());
        const indexedDb = new FakeIndexedDbFactory();
        const initialPicker = vi.fn(async () => originalDisk.handle);

        installEngineMock({ insertOutput: mergedUnsignedBytes, insertDisabledActions: [{ input: 0, action: 'signature' }] });
        const runtime = await loadBrowserFlowRuntime(root, indexedDb, initialPicker);

        const sourceRef = await runtime.store.registerFile(originalDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: originalDisk.handle,
        });
        const extraRef = await runtime.store.registerFile(new File([extraBytes], 'extra.pdf', { type: 'application/pdf' }), {
            kind: 'source',
            retention: 'transient',
            saveKind: 'pdf',
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);
        const initialRev = await runtime.store.getDocumentRevision(workingPath);
        const inserted = await runtime.pageOps.insertFile(workingPath, 1, 1, [extraRef], undefined, {
            expectedDocumentRevisionToken: initialRev.token,
        });
        if (!inserted.success) {
            throw new Error('Expected insert success');
        }

        // Choosing the original handle during forced Save As fails with typed signed-original reason.
        const { persistence } = runtime.createSession(
            workingPath,
            requireDocumentRef(opened.originalPath),
            inserted.documentRevision,
            opened.requiresSaveAsOnFirstSave === true,
        );
        const refused = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: inserted.documentRevision.token,
        });
        expect(refused.success).toBe(false);
        expect(refused.failure?.reason).toBe('signed-original');
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(signedBytes);

        // Reload into a fresh module graph with empty in-memory maps.
        const reloadPicker = vi
            .fn<() => Promise<FileSystemFileHandle>>()
            .mockResolvedValueOnce(originalDisk.handle)
            .mockResolvedValueOnce(copyDisk.handle);
        const reloaded = await runtime.simulateReload(reloadPicker);
        const recovered = await reloaded.claimBrowserWorkspaceCheckpoint('window-reloaded-insert');
        const recoveredTab = recovered?.tabs[0];
        expect(recoveredTab?.requiresSaveAsOnFirstSave).toBe(true);
        const recoveredWorking = requireDocumentRef(recoveredTab!.workingCopyRef!);
        const recoveredRev = await reloaded.store.getDocumentRevision(recoveredWorking);
        const reloadedSession = reloaded.createSession(
            recoveredWorking,
            requireDocumentRef(recoveredTab!.sourceRef!),
            recoveredRev,
            recoveredTab!.requiresSaveAsOnFirstSave === true,
        );

        const refusedAfterReload = await reloadedSession.persistence.saveWorkingCopy({
            expectedWorkingPath: recoveredWorking,
            expectedDocumentRevisionToken: recoveredRev.token,
        });
        expect(refusedAfterReload.success).toBe(false);
        expect(refusedAfterReload.failure?.reason).toBe('signed-original');
        expect(originalDisk.writeCount).toBe(0);

        const savedCopy = await reloadedSession.persistence.saveWorkingCopy({
            expectedWorkingPath: recoveredWorking,
            expectedDocumentRevisionToken: recoveredRev.token,
        });
        expect(savedCopy.success).toBe(true);
        expect(savedCopy.didSaveAs).toBe(true);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(signedBytes);
        expect(copyDisk.bytes).toEqual(mergedUnsignedBytes);

        // Inserting a signed PDF into an UNSIGNED original warns but still lets plain Save write in place.
        const unsignedRoot = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-unsigned-insert-'));
        onTestFinished(() => rm(unsignedRoot, { recursive: true, force: true }));
        const unsignedBytes = await makePdfBytes(1, 'UNSIGNED-ORIGINAL');
        const unsignedDisk = createDiskFile('unsigned-target.pdf', unsignedBytes);
        const unsignedPicker = vi.fn(async () => copyDisk.handle);
        installEngineMock({ insertOutput: mergedUnsignedBytes, insertDisabledActions: [{ input: 1, action: 'signature' }] });
        const unsignedRuntime = await loadBrowserFlowRuntime(unsignedRoot, new FakeIndexedDbFactory(), unsignedPicker);
        const unsignedSource = await unsignedRuntime.store.registerFile(unsignedDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: unsignedDisk.handle,
        });
        const signedInsertSource = await unsignedRuntime.store.registerFile(
            new File([signedBytes], 'signed-insert.pdf', { type: 'application/pdf' }),
            { kind: 'source', retention: 'transient', saveKind: 'pdf' },
        );
        const openedUnsigned = await unsignedRuntime.openDocumentPaths([unsignedSource]);
        if (!openedUnsigned || openedUnsigned.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const unsignedWorking = requireDocumentRef(openedUnsigned.workingPath);
        const unsignedRev = await unsignedRuntime.store.getDocumentRevision(unsignedWorking);
        const insertedIntoUnsigned = await unsignedRuntime.pageOps.insertFile(unsignedWorking, 1, 1, [signedInsertSource], undefined, {
            expectedDocumentRevisionToken: unsignedRev.token,
        });
        expect(insertedIntoUnsigned).toMatchObject({ success: true, losses: ['pageOps.signatureRemoved'] });
        if (!insertedIntoUnsigned.success) {
            throw new Error('Expected insert into unsigned PDF to succeed');
        }
        const unsignedSession = unsignedRuntime.createSession(
            unsignedWorking,
            requireDocumentRef(openedUnsigned.originalPath),
            insertedIntoUnsigned.documentRevision,
        );
        const savedInPlace = await unsignedSession.persistence.saveWorkingCopy({
            expectedWorkingPath: unsignedWorking,
            expectedDocumentRevisionToken: insertedIntoUnsigned.documentRevision.token,
        });
        expect(savedInPlace.success).toBe(true);
        expect(savedInPlace.didSaveAs).toBe(false);
        expect(unsignedPicker).not.toHaveBeenCalled();
        expect(unsignedDisk.writeCount).toBe(1);
        expect(unsignedDisk.bytes).toEqual(mergedUnsignedBytes);
    });

    it('keeps a signed original protected after deleting a page and after Undo restores the signed revision', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-delete-undo-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const signedBytes = await makePdfBytes(2, 'SIGNED-ORIGINAL');
        const deletedUnsignedBytes = await makePdfBytes(1, 'UNSIGNED-AFTER-DELETE');
        const originalDisk = createDiskFile('signed-two-page.pdf', signedBytes);
        const copyDisk = createDiskFile('signed-two-page-copy.pdf', new Uint8Array());
        const showSaveFilePicker = vi.fn(async () => copyDisk.handle);

        installEngineMock({
            deleteOutput: deletedUnsignedBytes,
            deleteDisabledActions: [{ input: 0, action: 'signature' }],
        });
        const runtime = await loadBrowserFlowRuntime(root, new FakeIndexedDbFactory(), showSaveFilePicker);
        const sourceRef = await runtime.store.registerFile(originalDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: originalDisk.handle,
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);
        const initialRev = await runtime.store.getDocumentRevision(workingPath);
        await runtime.fileCapability.retainDocumentRevisions(workingPath, [initialRev.token]);

        const deleted = await runtime.pageOps.delete(workingPath, [1], 2, {
            expectedDocumentRevisionToken: initialRev.token,
        });
        expect(deleted).toMatchObject({ success: true, losses: ['pageOps.signatureRemoved'] });
        if (!deleted.success) {
            throw new Error('Expected delete success');
        }

        // Undo back to the initial signed revision: protection stays active, matching desktop parity.
        const restoredRev = await runtime.fileCapability.restoreDocumentRevision(workingPath, initialRev.token, {
            expectedDocumentRevisionToken: deleted.documentRevision.token,
        });
        const { persistence } = runtime.createSession(
            workingPath,
            requireDocumentRef(opened.originalPath),
            restoredRev,
            opened.requiresSaveAsOnFirstSave === true,
        );
        const savedAfterUndo = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: restoredRev.token,
        });

        expect(savedAfterUndo.success).toBe(true);
        expect(savedAfterUndo.didSaveAs).toBe(true);
        expect(showSaveFilePicker).toHaveBeenCalledTimes(1);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(signedBytes);
        expect(copyDisk.bytes).toEqual(signedBytes);
    });

    it('protects a structurally signed PDF on ordinary edit Save and direct Save As picking the original', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-structural-signed-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const signedBytes = await makePdfBytes(1, 'SIGNED-ORIGINAL');
        const editedSignedBytes = await makePdfBytes(1, 'SIGNED-ORIGINAL-EDITED');
        const originalDisk = createDiskFile('signed-plain-edit.pdf', signedBytes);
        const copyDisk = createDiskFile('signed-plain-edit-copy.pdf', new Uint8Array());
        const showSaveFilePicker = vi
            .fn<() => Promise<FileSystemFileHandle>>()
            .mockResolvedValueOnce(originalDisk.handle)
            .mockResolvedValueOnce(copyDisk.handle);

        installEngineMock();
        const runtime = await loadBrowserFlowRuntime(root, new FakeIndexedDbFactory(), showSaveFilePicker);
        const sourceRef = await runtime.store.registerFile(originalDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: originalDisk.handle,
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);
        const initialRev = await runtime.store.getDocumentRevision(workingPath);
        await runtime.store.write(workingPath, editedSignedBytes, { expectedDocumentRevisionToken: initialRev.token });
        const editedRev = await runtime.store.getDocumentRevision(workingPath);
        const { persistence } = runtime.createSession(workingPath, requireDocumentRef(opened.originalPath), editedRev);

        // Direct Save As picking the original handle must refuse with signed-original.
        const refusedDirectSaveAs = await persistence.saveWorkingCopyAs(undefined, {
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: editedRev.token,
        });
        expect(refusedDirectSaveAs.success).toBe(false);
        expect(refusedDirectSaveAs.failure?.reason).toBe('signed-original');
        expect(originalDisk.writeCount).toBe(0);

        // Plain Save routes to Save As and writes only the new copy.
        const saved = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: editedRev.token,
        });
        expect(saved.success).toBe(true);
        expect(saved.didSaveAs).toBe(true);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(signedBytes);
        expect(copyDisk.bytes).toEqual(editedSignedBytes);
    });

    it('protects an incomplete repaired PDF (pagesMissing) on Save and across reload with -repaired.pdf and incomplete-original reason', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-incomplete-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const damagedBytes = await makePdfBytes(2, 'DAMAGED-MISSING-PAGES');
        const repairedBytes = await makePdfBytes(1, 'REPAIRED-COPY');
        const editedBytes = await makePdfBytes(1, 'REPAIRED-EDITED');
        const originalDisk = createDiskFile('damaged-report.pdf', damagedBytes);
        const copyDisk = createDiskFile('damaged-report-repaired.pdf', new Uint8Array());
        const indexedDb = new FakeIndexedDbFactory();
        const pickerSuggestions: Array<string | undefined> = [];
        const initialPicker = vi.fn(async (opts?: { suggestedName?: string }) => {
            pickerSuggestions.push(opts?.suggestedName);
            return originalDisk.handle;
        });

        installEngineMock({ repairedOutput: repairedBytes });
        const runtime = await loadBrowserFlowRuntime(root, indexedDb, initialPicker);
        const sourceRef = await runtime.store.registerFile(originalDisk.toFile(), {
            saveKind: 'pdf',
            saveHandle: originalDisk.handle,
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        expect(opened).toMatchObject({
            kind: 'pdf',
            pagesMissing: true,
            requiresSaveAsOnFirstSave: true,
        });
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);
        const initialRev = await runtime.store.getDocumentRevision(workingPath);
        await runtime.store.write(workingPath, editedBytes, { expectedDocumentRevisionToken: initialRev.token });
        const editedRev = await runtime.store.getDocumentRevision(workingPath);

        const { persistence } = runtime.createSession(
            workingPath,
            requireDocumentRef(opened.originalPath),
            editedRev,
            opened.requiresSaveAsOnFirstSave === true,
        );
        const refused = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: editedRev.token,
        });
        expect(refused.success).toBe(false);
        expect(refused.failure?.reason).toBe('incomplete-original');
        expect(pickerSuggestions).toEqual(['damaged-report-repaired.pdf']);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(damagedBytes);

        // Reload and verify protection, suggestedName, and typed reason survive.
        const reloadSuggestions: Array<string | undefined> = [];
        const reloadPicker = vi
            .fn<(opts?: { suggestedName?: string }) => Promise<FileSystemFileHandle>>()
            .mockImplementationOnce(async (opts) => {
                reloadSuggestions.push(opts?.suggestedName);
                return originalDisk.handle;
            })
            .mockImplementationOnce(async (opts) => {
                reloadSuggestions.push(opts?.suggestedName);
                return copyDisk.handle;
            });
        const reloaded = await runtime.simulateReload(reloadPicker);
        const recovered = await reloaded.claimBrowserWorkspaceCheckpoint('window-reloaded-incomplete');
        const recoveredTab = recovered?.tabs[0];
        expect(recoveredTab?.requiresSaveAsOnFirstSave).toBe(true);
        const recoveredWorking = requireDocumentRef(recoveredTab!.workingCopyRef!);
        const recoveredRev = await reloaded.store.getDocumentRevision(recoveredWorking);
        const reloadedSession = reloaded.createSession(
            recoveredWorking,
            requireDocumentRef(recoveredTab!.sourceRef!),
            recoveredRev,
            recoveredTab!.requiresSaveAsOnFirstSave === true,
        );

        const refusedReload = await reloadedSession.persistence.saveWorkingCopy({
            expectedWorkingPath: recoveredWorking,
            expectedDocumentRevisionToken: recoveredRev.token,
        });
        expect(refusedReload.success).toBe(false);
        expect(refusedReload.failure?.reason).toBe('incomplete-original');
        expect(originalDisk.writeCount).toBe(0);

        const savedCopy = await reloadedSession.persistence.saveWorkingCopy({
            expectedWorkingPath: recoveredWorking,
            expectedDocumentRevisionToken: recoveredRev.token,
        });
        expect(savedCopy.success).toBe(true);
        expect(savedCopy.didSaveAs).toBe(true);
        expect(reloadSuggestions).toEqual(['damaged-report-repaired.pdf', 'damaged-report-repaired.pdf']);
        expect(originalDisk.writeCount).toBe(0);
        expect(originalDisk.bytes).toEqual(damagedBytes);
        expect(copyDisk.bytes).toEqual(editedBytes);
    });

    it('warns on disabled form actions and damaged attachments without protecting the original or forcing Save As', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-warn-only-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const originalBytes = await makePdfBytes(2, 'FORM-WITH-ACTIONS');
        const deletedBytes = await makePdfBytes(1, 'AFTER-DELETE-ACTIONS');
        const disk = createDiskFile('form-actions.pdf', originalBytes);
        const showSaveFilePicker = vi.fn(async () => {
            throw new Error('Save As picker must not open for warn-only losses');
        });

        installEngineMock({
            deleteOutput: deletedBytes,
            deleteDisabledActions: [
                { input: 0, action: 'script' },
                { input: 0, action: 'calculation' },
            ],
            deleteDamagedAttachments: [2],
        });
        const runtime = await loadBrowserFlowRuntime(root, new FakeIndexedDbFactory(), showSaveFilePicker);
        const sourceRef = await runtime.store.registerFile(disk.toFile(), {
            saveKind: 'pdf',
            saveHandle: disk.handle,
        });
        const opened = await runtime.openDocumentPaths([sourceRef]);
        if (!opened || opened.kind !== 'pdf') {
            throw new Error('Expected PDF open result');
        }
        const workingPath = requireDocumentRef(opened.workingPath);
        const initialRev = await runtime.store.getDocumentRevision(workingPath);

        const deleted = await runtime.pageOps.delete(workingPath, [1], 2, {
            expectedDocumentRevisionToken: initialRev.token,
        });
        expect(deleted).toMatchObject({
            success: true,
            losses: ['pageOps.attachmentsDamaged', 'pageOps.scriptDisabled', 'pageOps.calculationDisabled'],
        });
        if (!deleted.success) {
            throw new Error('Expected delete success');
        }

        const { persistence } = runtime.createSession(
            workingPath,
            requireDocumentRef(opened.originalPath),
            deleted.documentRevision,
            opened.requiresSaveAsOnFirstSave === true,
        );
        const saved = await persistence.saveWorkingCopy({
            expectedWorkingPath: workingPath,
            expectedDocumentRevisionToken: deleted.documentRevision.token,
        });

        expect(saved.success).toBe(true);
        expect(saved.didSaveAs).toBe(false);
        expect(showSaveFilePicker).not.toHaveBeenCalled();
        expect(disk.writeCount).toBe(1);
        expect(disk.bytes).toEqual(deletedBytes);
    });

    it('cleans up protection on close and Save As retirement and never lets a healthy replacement inherit earlier protection', async () => {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-protected-lifecycle-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));

        const damagedBytes = await makePdfBytes(2, 'DAMAGED-MISSING-PAGES');
        const repairedBytes = await makePdfBytes(1, 'REPAIRED-COPY');
        const healthyBytes = await makePdfBytes(2, 'HEALTHY-REPLACEMENT');
        const editedHealthyBytes = await makePdfBytes(2, 'HEALTHY-EDITED');
        const disk = createDiskFile('report.pdf', damagedBytes);
        const copyDisk = createDiskFile('report-repaired.pdf', new Uint8Array());
        const showSaveFilePicker = vi.fn(async () => copyDisk.handle);

        installEngineMock({ repairedOutput: repairedBytes });
        const runtime = await loadBrowserFlowRuntime(root, new FakeIndexedDbFactory(), showSaveFilePicker);

        // 1. Open damaged file; persisted protection record is written.
        const damagedSource = await runtime.store.registerFile(disk.toFile(), {
            saveKind: 'pdf',
            saveHandle: disk.handle,
        });
        const openedDamaged = await runtime.openDocumentPaths([damagedSource]);
        if (!openedDamaged || openedDamaged.kind !== 'pdf') {
            throw new Error('Expected damaged open');
        }
        const damagedWorking = requireDocumentRef(openedDamaged.workingPath);
        expect(await runtime.durableStore.port.list('signed-originals')).toHaveLength(1);

        // 2. Replace the file on disk with a healthy PDF while the damaged tab is STILL open and reopen the SAME sourceRef.
        disk.bytes = healthyBytes.slice();
        disk.lastModified += 5_000;
        const openedHealthyWhileOpen = await runtime.openDocumentPaths([damagedSource]);
        if (!openedHealthyWhileOpen || openedHealthyWhileOpen.kind !== 'pdf') {
            throw new Error('Expected healthy open');
        }
        expect(openedHealthyWhileOpen.requiresSaveAsOnFirstSave).not.toBe(true);
        const healthyWorking1 = requireDocumentRef(openedHealthyWhileOpen.workingPath);
        const healthyRev1 = await runtime.store.getDocumentRevision(healthyWorking1);
        await runtime.store.write(healthyWorking1, editedHealthyBytes, { expectedDocumentRevisionToken: healthyRev1.token });
        const healthyEditedRev1 = await runtime.store.getDocumentRevision(healthyWorking1);
        const healthySession1 = runtime.createSession(
            healthyWorking1,
            requireDocumentRef(openedHealthyWhileOpen.originalPath),
            healthyEditedRev1,
        );
        const savedHealthy1 = await healthySession1.persistence.saveWorkingCopy({
            expectedWorkingPath: healthyWorking1,
            expectedDocumentRevisionToken: healthyEditedRev1.token,
        });
        expect(savedHealthy1.success).toBe(true);
        expect(savedHealthy1.didSaveAs).toBe(false);
        expect(showSaveFilePicker).not.toHaveBeenCalled();
        expect(disk.writeCount).toBe(1);
        expect(disk.bytes).toEqual(editedHealthyBytes);

        // 3. Close the damaged tab and verify its persisted protection entry is removed, then reopen the same sourceRef healthy.
        await runtime.fileCapability.cleanupFile(damagedWorking);
        await runtime.fileCapability.cleanupFile(healthyWorking1);
        await vi.waitFor(async () => {
            expect(await runtime.durableStore.port.list('signed-originals')).toEqual([]);
        });
        const openedHealthyAfterClose = await runtime.openDocumentPaths([damagedSource]);
        if (!openedHealthyAfterClose || openedHealthyAfterClose.kind !== 'pdf') {
            throw new Error('Expected healthy open after close');
        }
        expect(openedHealthyAfterClose.requiresSaveAsOnFirstSave).not.toBe(true);
        await runtime.fileCapability.cleanupFile(requireDocumentRef(openedHealthyAfterClose.workingPath));

        // 4. Open a second damaged file, Save As to a new copy, verify old protection retires and new copy saves in place.
        disk.bytes = damagedBytes.slice();
        disk.lastModified += 5_000;
        const damagedSource2 = await runtime.store.registerFile(disk.toFile(), {
            saveKind: 'pdf',
            saveHandle: disk.handle,
        });
        const openedDamaged2 = await runtime.openDocumentPaths([damagedSource2]);
        if (!openedDamaged2 || openedDamaged2.kind !== 'pdf') {
            throw new Error('Expected second damaged open');
        }
        const damagedWorking2 = requireDocumentRef(openedDamaged2.workingPath);
        const damagedRev2 = await runtime.store.getDocumentRevision(damagedWorking2);
        const damagedSession2 = runtime.createSession(
            damagedWorking2,
            requireDocumentRef(openedDamaged2.originalPath),
            damagedRev2,
            openedDamaged2.requiresSaveAsOnFirstSave === true,
        );
        const savedAsCopy = await damagedSession2.persistence.saveWorkingCopy({
            expectedWorkingPath: damagedWorking2,
            expectedDocumentRevisionToken: damagedRev2.token,
        });
        expect(savedAsCopy.success).toBe(true);
        expect(savedAsCopy.didSaveAs).toBe(true);
        expect(showSaveFilePicker).toHaveBeenCalledTimes(1);
        await vi.waitFor(async () => {
            expect(await runtime.durableStore.port.list('signed-originals')).toEqual([]);
        });

        // Editing and saving the adopted copy writes in place without opening the Save As picker again.
        const adoptedWorking = requireDocumentRef(damagedSession2.sessionState.workingCopyPath.value!);
        const adoptedRev = await runtime.store.getDocumentRevision(adoptedWorking);
        await runtime.store.write(adoptedWorking, editedHealthyBytes, { expectedDocumentRevisionToken: adoptedRev.token });
        const adoptedEditedRev = await runtime.store.getDocumentRevision(adoptedWorking);
        damagedSession2.sessionState.documentRevisionInfo.value = adoptedEditedRev;
        const savedAdoptedInPlace = await damagedSession2.persistence.saveWorkingCopy({
            expectedWorkingPath: adoptedWorking,
            expectedDocumentRevisionToken: adoptedEditedRev.token,
        });
        expect(savedAdoptedInPlace.success).toBe(true);
        expect(savedAdoptedInPlace.didSaveAs).toBe(false);
        expect(showSaveFilePicker).toHaveBeenCalledTimes(1);
        expect(copyDisk.writeCount).toBe(2);
        expect(copyDisk.bytes).toEqual(editedHealthyBytes);
    });
});
