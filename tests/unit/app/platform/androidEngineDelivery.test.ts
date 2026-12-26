// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { collectDocuments } from '@document-store/collectDocuments';
import type { IScanCleanupOptions, TScanCleanupJobState } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { browserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import type { TDocumentNotice } from '@app/utils/managedDocuments';

const PDF = '%PDF-1.7 finished';

/** The foreground service: one slot, and a finished output that lives until it is acknowledged. */
const service = vi.hoisted(() => ({
    job: undefined as { id: string; kind: string; phase: 'complete'; size: number } | undefined,
    report: {} as unknown,
    acknowledged: [] as string[],
    refuseAcknowledgements: 0,
    next: 0,
    wake: undefined as ((event: { route: string }) => void) | undefined,
}));
vi.mock('@app/platform/android/bridge', () => ({
    evbShell: {
        onEngineJob: async (listener: (event: { route: string }) => void) => {
            service.wake = listener;
            return { remove: async () => {} };
        },
        engineStatus: async () => ({ visible: true, ...(service.job ? { job: service.job, report: service.report } : {}) }),
        submitEngine: async ({ kind }: { kind: string }) => {
            if (service.job) {
                throw new Error('Finish the current job first');
            }
            service.next += 1;
            service.job = { id: `job-${service.next}`, kind, phase: 'complete', size: 17 };
            return { id: service.job.id };
        },
        acknowledgeEngine: async (id: string) => {
            if (service.refuseAcknowledgements > 0) {
                service.refuseAcknowledgements -= 1;
                throw new Error('The service is restarting');
            }
            if (service.job?.id === id) {
                service.acknowledged.push(id);
                service.job = undefined;
            }
        },
        promptEngine: async () => ({ action: 'later' }),
        cancelEngine: async () => {},
        beginDocument: async () => ({ id: 'input' }),
        finishDocument: async () => ({ ok: true }),
        takeDocumentIntent: async () => ({ files: [] }),
        takeDocumentNotice: async () => ({}),
    },
}));
vi.mock('@app/platform/android/androidDocumentTransport', () => ({ blobChunks: () => [], sendDocument: async () => 'input' }));

const OPTIONS: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};
const SUMMARY = {
    inputPages: 1,
    outputPages: 1,
    spreadsSplit: 0,
    offcutsDiscarded: 0,
    deskewSkipped: 0,
    cropSkipped: 0,
    excludedPages: 0,
    blankPagesSkipped: 0,
    warnings: [],
};

describe('Android finished result delivery', () => {
    let port: ReturnType<typeof createMemoryStorePort>;
    let notices: TDocumentNotice[];
    let stop: Array<() => void>;

    /** A new page process over the same storage, as after Android stopped the previous one. */
    async function startProcess() {
        vi.resetModules();
        const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
        const { androidSafPublication, installAndroidDocuments } = await import('@app/platform/android/androidExternalDocuments');
        const { getExternalDocuments } = await import('@app/platform/browser/externalDocuments');
        const { onDocumentNotice: listen } = await import('@app/utils/managedDocuments');
        const { runAndroidEngine } = await import('@app/platform/android/androidEngine');
        // Recovery loads this large module on demand; loading it here keeps that out of each wait below.
        await import('@app/platform/browser-api/public');
        // No window checkpoint here: an unsaved result must survive on its own record.
        browserDocumentStore.onDirectoryEdited = async () => true;
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({
            durable: { port, publication: androidSafPublication },
            memory: { port: createMemoryStorePort(), publication: androidSafPublication },
        });
        stop.push(listen((notice) => notices.push(notice)));
        return {
            store: browserDocumentStore,
            runAndroidEngine,
            /** Resolves the refs the workspace is asked to open from now on. */
            subscribe() {
                const opened: TDocumentRef[] = [];
                installAndroidDocuments();
                stop.push(getExternalDocuments()!.subscribe((refs) => opened.push(...refs)));
                return opened;
            },
            /** A combine of one picture, as the open dialog starts it. */
            async combine() {
                const { createCombinedPdfFromPaths } = await import('@app/platform/browser-api/createCombinedPdfFromPaths');
                const picture = await browserDocumentStore.createStoredDocument('scan.jpg', new Uint8Array([1]), {
                    kind: 'source',
                    mimeType: 'image/jpeg',
                });
                return createCombinedPdfFromPaths([picture], undefined, { fileName: 'scan.pdf', kind: 'source', retention: 'durable' });
            },
            /** What the next start does with the stored documents once this process is gone. */
            async restart() {
                await Promise.all(browserDocumentStore.openEntries().map((entry) => browserDocumentStore.release(entry.ref)));
                return collectDocuments({ port, publication: androidSafPublication }, async () => () => {});
            },
            async cleanUp() {
                const { browserScanCleanupCapability } = await import('@app/platform/browser-api/browserScanCleanupCapability');
                const source = requireDocumentRef('browser://documents/book/book.pdf');
                if (!(await browserDocumentStore.exists(source))) {
                    await browserDocumentStore.createStoredDocument('book.pdf', new TextEncoder().encode('%PDF-source'), {
                        kind: 'source',
                        mimeType: 'application/pdf',
                        ref: source,
                        memoryFallback: false,
                    });
                }
                const { token } = await browserDocumentStore.getDocumentRevision(source);
                const finished = Promise.withResolvers<TScanCleanupJobState>();
                stop.push(
                    browserScanCleanupCapability.onJobState((state) => {
                        if (state.status === 'completed' || state.status === 'failed' || state.status === 'canceled') {
                            finished.resolve(state);
                        }
                    }),
                );
                await browserScanCleanupCapability.start({
                    sourcePdfPath: source,
                    ownerId: 'tab',
                    documentRevision: token,
                    options: OPTIONS,
                });
                return finished.promise;
            },
        };
    }

    beforeEach(() => {
        port = createMemoryStorePort();
        notices = [];
        stop = [];
        Object.assign(service, { job: undefined, report: { pageCount: 1, summary: SUMMARY }, acknowledged: [], refuseAcknowledgements: 0 });
        vi.stubGlobal('__EVB_ANDROID_SHELL__', true);
        vi.stubGlobal('fetch', async () => {
            if (!service.job) {
                return new Response(null, { status: 404 });
            }
            return new Response(PDF);
        });
    });
    afterEach(() => {
        stop.forEach((end) => end());
        localStorage.clear();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('acknowledges a cleanup only after its document is stored', async () => {
        const app = await startProcess();
        const create = app.store.createStoredDocument.bind(app.store);
        const acknowledgedAtStore: number[] = [];
        vi.spyOn(app.store, 'createStoredDocument').mockImplementation(async (name, data, options) => {
            const ref = await create(name, data, options);
            if (options.kind === 'output') {
                acknowledgedAtStore.push(service.acknowledged.length);
            }
            return ref;
        });
        const state = await app.cleanUp();
        expect(state.status).toBe('completed');
        expect(acknowledgedAtStore).toEqual([0]);
        await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
    });

    it('delivers a cleanup that did not fit on the device once there is space', async () => {
        const app = await startProcess();
        const opened = app.subscribe();
        const create = app.store.createStoredDocument.bind(app.store);
        let full = true;
        let failedWrites = 0;
        vi.spyOn(app.store, 'createStoredDocument').mockImplementation(async (name, data, options) => {
            if (full && options.mimeType === 'application/pdf' && name !== 'book.pdf') {
                failedWrites += 1;
                throw new DOMException('The document store is full', 'QuotaExceededError');
            }
            return create(name, data, options);
        });
        expect((await app.cleanUp()).status).toBe('failed');
        await vi.waitFor(() => expect(notices).toHaveLength(1));
        const beforeWake = failedWrites;
        service.wake?.({ route: 'job' });
        await vi.waitFor(() => expect(failedWrites).toBeGreaterThan(beforeWake));
        expect(notices).toHaveLength(1);
        expect(service.acknowledged).toEqual([]);
        expect(opened).toEqual([]);

        full = false;
        const notice = notices[0]!;
        if (notice.kind !== 'result-unsaved') {
            throw new Error(`Unexpected notice ${notice.kind}`);
        }
        notice.retry();
        await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
        expect(opened).toHaveLength(1);
        expect(await (await app.store.readableBlob(opened[0]!)).text()).toBe(PDF);
    });

    it.each(['cleanup', 'optimize'] as const)(
        'offers a finished %s as a document of its own when its source was edited meanwhile',
        async (route) => {
            const app = await startProcess();
            const opened = app.subscribe();
            const { evbShell } = await import('@app/platform/android/bridge');
            const submit = evbShell.submitEngine;
            const source = requireDocumentRef('browser://documents/book/book.pdf');
            vi.spyOn(evbShell, 'submitEngine').mockImplementation(async (job) => {
                const { token } = await app.store.getDocumentRevision(source);
                await app.store.write(source, new TextEncoder().encode('%PDF-edited'), { expectedDocumentRevisionToken: token });
                return submit(job);
            });
            if (route === 'cleanup') {
                expect((await app.cleanUp()).status).toBe('failed');
            } else {
                service.report = { outcome: 'ready', warnings: [], originalBytes: 20, optimizedBytes: 17, optimizedPages: 1, pageCount: 1 };
                await app.store.createStoredDocument('book.pdf', new TextEncoder().encode('%PDF-source'), {
                    kind: 'source',
                    mimeType: 'application/pdf',
                    ref: source,
                    memoryFallback: false,
                });
                const { prepareBrowserOptimizedPdfCandidate } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
                await expect(prepareBrowserOptimizedPdfCandidate(source, { preset: 'highQuality' })).rejects.toThrow();
            }
            await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
            expect(opened).toHaveLength(1);
            expect(opened).not.toContain(source);
            expect(await (await app.store.readableBlob(opened[0]!)).text()).toBe(PDF);
            expect(await (await app.store.readableBlob(source)).text()).toBe('%PDF-edited');
            const id = browserDocumentRefId(opened[0]!);
            expect((await app.restart()).unsaved).toContain(id);
        },
    );

    it('delivers a combined PDF again when the device is full as it is stored', async () => {
        const app = await startProcess();
        const opened = app.subscribe();
        const copyIn = port.copyIn.bind(port);
        let full = true;
        vi.spyOn(port, 'copyIn').mockImplementation(async (source, path, withWitness) => {
            if (full && service.job) {
                full = false;
                throw new DOMException('The document store is full', 'QuotaExceededError');
            }
            return copyIn(source, path, withWitness);
        });
        await expect(app.combine()).rejects.toThrow('full');
        await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
        expect(opened).toHaveLength(1);
        expect(await (await app.store.readableBlob(opened[0]!)).text()).toBe(PDF);
    });

    it.each(['cleanup', 'combine', 'recovery'] as const)(
        'finds a finished %s again when Android stops EVB after the acknowledgement and before a tab has it',
        async (route) => {
            if (route === 'recovery') {
                service.job = { id: 'orphan', kind: 'optimize', phase: 'complete', size: 17 };
            }
            const app = await startProcess();
            let result: string | undefined;
            if (route === 'recovery') {
                const opened = app.subscribe();
                await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
                [result] = opened;
            } else if (route === 'combine') {
                result = await app.combine();
            } else {
                const state = await app.cleanUp();
                result = state.status === 'completed' ? state.outputPdfPath : undefined;
            }
            await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
            const id = browserDocumentRefId(result!);
            expect(await app.restart()).toMatchObject({ unsaved: [id], removed: expect.not.arrayContaining([id]) });
        },
    );

    it.each(['healthy', 'missing', 'short', 'wrong bytes', 'missing manifest', 'corrupt manifest'] as const)(
        'rechecks a live cleanup after a lost acknowledgement with localStorage intact (%s)',
        async (condition) => {
            const first = await startProcess();
            const ack = vi.spyOn((await import('@app/platform/android/bridge')).evbShell, 'acknowledgeEngine');
            ack.mockReturnValue(new Promise(() => {}));
            const state = await first.cleanUp();
            if (state.status !== 'completed') {
                throw new Error('Expected a completed cleanup');
            }
            await vi.waitFor(() => expect(ack).toHaveBeenCalled());
            const job = service.job!.id;
            const ref = requireDocumentRef(state.outputPdfPath);
            const id = browserDocumentRefId(ref);
            expect((await first.restart()).unsaved).toContain(id);
            ack.mockRestore();
            const dir = 'documents/' + id;
            const name = (await port.list(dir)).find((file) => file !== 'manifest.json')!;
            const path = dir + '/' + name;
            expect(new TextDecoder().decode(await port.read(path))).toBe(PDF);
            if (condition === 'missing') {
                await port.remove(path);
            } else if (condition === 'missing manifest') {
                await port.remove(dir + '/manifest.json');
            } else if (condition === 'corrupt manifest') {
                await port.writeAtomic(dir + '/manifest.json', new TextEncoder().encode('{not-json'));
            } else if (condition !== 'healthy') {
                await port.writeAtomic(
                    path,
                    new TextEncoder().encode(condition === 'short' ? PDF.slice(0, -1) : PDF.replace('finished', 'damaged!')),
                );
            }

            // Startup restored the named working tab. The same localStorage survived the stop.
            const second = await startProcess();
            second.store.nameSource(ref, ref);
            await second.store.documentOf(ref);
            const opened = second.subscribe();
            await vi.waitFor(() => expect(service.acknowledged).toEqual([job]));
            expect(notices).toEqual([]);
            expect(localStorage.getItem('evb-viewer:android:engine-outcome')).toBeNull();
            if (condition === 'healthy') {
                expect(opened).toEqual([]);
                expect(await (await second.store.readableBlob(ref)).text()).toBe(PDF);
            } else {
                expect(opened).toHaveLength(1);
                expect(opened[0]).not.toBe(ref);
                expect(await (await second.store.readableBlob(opened[0]!)).text()).toBe(PDF);
            }
        },
    );

    it('keeps the service copy when a damaged live cleanup cannot recover separately until space is free', async () => {
        const first = await startProcess();
        const ack = vi.spyOn((await import('@app/platform/android/bridge')).evbShell, 'acknowledgeEngine');
        ack.mockReturnValue(new Promise(() => {}));
        const state = await first.cleanUp();
        if (state.status !== 'completed') {
            throw new Error('Expected a completed cleanup');
        }
        await vi.waitFor(() => expect(ack).toHaveBeenCalled());
        const job = service.job!.id;
        const ref = requireDocumentRef(state.outputPdfPath);
        const id = browserDocumentRefId(ref);
        await first.restart();
        ack.mockRestore();
        const dir = 'documents/' + id;
        const name = (await port.list(dir)).find((file) => file !== 'manifest.json')!;
        await port.remove(dir + '/' + name);

        const second = await startProcess();
        const create = second.store.createStoredDocument.bind(second.store);
        let full = true;
        vi.spyOn(second.store, 'createStoredDocument').mockImplementation(async (...args) => {
            if (full) {
                throw new DOMException('The document store is full', 'QuotaExceededError');
            }
            return create(...args);
        });
        second.store.nameSource(ref, ref);
        await second.store.documentOf(ref);
        const opened = second.subscribe();
        await vi.waitFor(() => expect(notices[0]?.kind).toBe('result-unsaved'));
        expect(service.acknowledged).toEqual([]);
        expect(service.job?.id).toBe(job);
        expect(opened).toEqual([]);

        full = false;
        const notice = notices[0]!;
        if (notice.kind === 'result-unsaved') {
            notice.retry();
        }
        await vi.waitFor(() => expect(service.acknowledged).toEqual([job]));
        expect(opened).toHaveLength(1);
        expect(opened[0]).not.toBe(ref);
        expect(await (await second.store.readableBlob(opened[0]!)).text()).toBe(PDF);
        expect(localStorage.getItem('evb-viewer:android:engine-outcome')).toBeNull();
    });

    it('does not interpret an older bare job receipt as permission to delete a PDF', async () => {
        service.job = { id: 'orphan', kind: 'scan-convert', phase: 'complete', size: PDF.length };
        localStorage.setItem('evb-viewer:android:settled-engine-job', 'orphan');
        const second = await startProcess();
        const opened = second.subscribe();
        await vi.waitFor(() => expect(service.acknowledged).toEqual(['orphan']));
        expect(opened).toHaveLength(1);
        expect(await (await second.store.readableBlob(opened[0]!)).text()).toBe(PDF);
    });

    it('honors an intentional discard after a restart even when acknowledgement was interrupted', async () => {
        const first = await startProcess();
        const ack = vi.spyOn((await import('@app/platform/android/bridge')).evbShell, 'acknowledgeEngine');
        ack.mockReturnValue(new Promise(() => {}));
        vi.spyOn(first.store, 'createStoredDocument').mockRejectedValue(new DOMException('full', 'QuotaExceededError'));
        service.job = { id: 'orphan', kind: 'scan-convert', phase: 'complete', size: PDF.length };
        first.subscribe();
        await vi.waitFor(() => expect(notices[0]?.kind).toBe('result-unsaved'));
        const notice = notices[0]!;
        if (notice.kind === 'result-unsaved') {
            void notice.discard();
        }
        await vi.waitFor(() => expect(ack).toHaveBeenCalled());
        await first.restart();
        ack.mockRestore();
        const second = await startProcess();
        const opened = second.subscribe();
        await vi.waitFor(() => expect(service.acknowledged).toEqual(['orphan']));
        expect(opened).toEqual([]);
        expect((await second.restart()).unsaved).toEqual([]);
        expect(localStorage.getItem('evb-viewer:android:engine-outcome')).toBeNull();
    });

    async function interruptedRecovery() {
        const first = await startProcess();
        const acknowledge = vi.spyOn((await import('@app/platform/android/bridge')).evbShell, 'acknowledgeEngine');
        acknowledge.mockReturnValue(new Promise(() => {}));
        service.job = { id: 'orphan', kind: 'optimize', phase: 'complete', size: 17 };
        const [ref] = await vi.waitFor(async () => {
            const opened = first.subscribe();
            await vi.waitFor(() => expect(acknowledge).toHaveBeenCalled());
            return opened;
        });
        await first.restart();
        acknowledge.mockRestore();
        return ref!;
    }

    it.each(['missing', 'short', 'unreadable manifest'] as const)(
        'retains the native PDF when recovery encounters damage (%s)',
        async (damage) => {
            const ref = await interruptedRecovery();
            const dir = 'documents/' + browserDocumentRefId(ref);
            const manifest = await port.read(dir + '/manifest.json');
            const revision = (await port.list(dir)).find((name) => name !== 'manifest.json')!;
            const path = dir + '/' + revision;
            expect(new TextDecoder().decode(await port.read(path))).toBe(PDF);
            const second = await startProcess();
            if (damage === 'unreadable manifest') {
                vi.spyOn(port, 'read').mockRejectedValueOnce(new Error('transient read failure'));
            } else {
                localStorage.clear();
                if (damage === 'missing') {
                    await port.remove(path);
                } else {
                    await port.writeAtomic(path, new TextEncoder().encode(PDF.slice(0, -1)));
                }
                second.store.nameSource(ref, ref);
                expect((await second.store.documentOf(ref))?.state().damaged).toBe(true);
            }
            const reopened = second.subscribe();
            await vi.waitFor(() => expect(notices.length + service.acknowledged.length).toBeGreaterThan(0));
            expect(service.acknowledged).toEqual([]);
            expect(service.job?.id).toBe('orphan');
            expect(reopened).toEqual([]);
            expect(await port.read(dir + '/manifest.json')).toEqual(manifest);
            const notice = notices[0]!;
            expect(notice.kind).toBe('result-unsaved');
            if (damage === 'unreadable manifest' && notice.kind === 'result-unsaved') {
                notice.retry();
                await vi.waitFor(() => expect(service.acknowledged).toEqual(['orphan']));
                expect(await (await second.store.readableBlob(ref)).text()).toBe(PDF);
            }
        },
    );

    it.each([PDF, '%PDF-edited'])('keeps a restored working copy without reopening or replacing %s', async (bytes) => {
        const ref = await interruptedRecovery();
        localStorage.clear();
        const second = await startProcess();
        second.store.nameSource(ref, ref);
        await second.store.documentOf(ref);
        if (bytes !== PDF) {
            const { token } = await second.store.getDocumentRevision(ref);
            await second.store.write(ref, new TextEncoder().encode(bytes), { expectedDocumentRevisionToken: token });
        }
        const reopened = second.subscribe();
        await vi.waitFor(() => expect(service.acknowledged).toEqual(['orphan']));
        expect(reopened).toEqual([]);
        expect(await (await second.store.readableBlob(ref)).text()).toBe(bytes);
    });

    it('frees the service when the reader discards a result that cannot be stored', async () => {
        const app = await startProcess();
        const opened = app.subscribe();
        vi.spyOn(app.store, 'createStoredDocument').mockRejectedValue(new DOMException('full', 'QuotaExceededError'));
        const { hold } = await app.runAndroidEngine({ kind: 'optimize', options: {} }, [new Blob(['a'])], { hold: true });
        hold!.keep();
        await vi.waitFor(() => expect(notices).toHaveLength(1));
        const notice = notices[0]!;
        await (notice.kind === 'result-unsaved' ? notice.discard() : undefined);
        expect(service.job).toBeUndefined();
        expect(opened).toEqual([]);
    });

    it('imports a result one time when Android stops EVB between the import and the acknowledgement', async () => {
        service.job = { id: 'orphan', kind: 'scan-convert', phase: 'complete', size: 17 };
        const first = await startProcess();
        const never = vi.spyOn((await import('@app/platform/android/bridge')).evbShell, 'acknowledgeEngine');
        never.mockReturnValue(new Promise(() => {}));
        const firstOpened = first.subscribe();
        await vi.waitFor(() => expect(never).toHaveBeenCalled());
        await first.store.release(firstOpened[0]!);
        never.mockRestore();
        // The receipt was lost with the process, so only the document's own id can prevent a copy.
        localStorage.clear();

        const second = await startProcess();
        const create = vi.spyOn(second.store, 'createStoredDocument');
        const secondOpened = second.subscribe();
        await vi.waitFor(() => expect(service.acknowledged).toEqual(['orphan']));
        expect(secondOpened).toEqual(firstOpened);
        expect(create).not.toHaveBeenCalled();
    });

    it('does not bring back a stored result whose acknowledgement was lost', async () => {
        const app = await startProcess();
        const opened = app.subscribe();
        service.refuseAcknowledgements = 1;
        expect((await app.cleanUp()).status).toBe('completed');
        await vi.waitFor(() => expect(service.acknowledged).toHaveLength(1));
        expect(opened).toEqual([]);
    });

    it('drops a held result when its caller is cancelled', async () => {
        const app = await startProcess();
        const opened = app.subscribe();
        const controller = new AbortController();
        const { hold } = await app.runAndroidEngine({ kind: 'ocr', options: {} }, [new Blob(['a'])], {
            hold: true,
            signal: controller.signal,
        });
        controller.abort();
        await hold?.release();
        expect(service.acknowledged).toHaveLength(1);
        expect(opened).toEqual([]);
    });

    it('releases a held result once, and refuses other work until then', async () => {
        const app = await startProcess();
        const run = () => app.runAndroidEngine({ kind: 'ocr', options: {} }, [new Blob(['a'])], { hold: true });
        const { hold, output } = await run();
        expect(await output!.text()).toBe(PDF);
        await expect(run()).rejects.toThrow('busy');
        expect(service.acknowledged).toEqual([]);
        await hold!.release();
        await hold!.release();
        hold!.keep();
        expect(service.acknowledged).toHaveLength(1);
        await expect(run()).resolves.toMatchObject({ output: expect.any(Blob) });
    });
});
