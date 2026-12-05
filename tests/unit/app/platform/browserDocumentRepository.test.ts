import {mkdtemp, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, expect, it, vi} from 'vitest';
import {BrowserDocumentStore} from '@app/platform/browser/browserDocumentRepository';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {createBrowserScanCleanupConversionOwner} from '@app/platform/browser-api/createBrowserScanCleanupConversionOwner';
import * as scanCleanupSources from '@app/platform/browser-api/browserScanCleanupSources';
import * as scanCleanupConversion from '@app/platform/browser-api/runBrowserScanCleanupConversion';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import type {IScanCleanupStartRequest, TScanCleanupJobState} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {browserPublication, rememberFileHandle} from '@app/platform/browser/browserPublication';
import {contentWitness} from '@document-store/contentWitness';
import {openDocument} from '@document-store/documentDirectory';
import {createNodeStorePort} from '@document-store/nodeStorePort';
import {BROWSER_DOCUMENT_CHUNK_SIZE} from '@app/platform/browser/browserDocumentConstants';
import {createMemoryStorePort, storeFileBlob} from '@app/platform/browser/browserStorePort';
import {browserDocumentRefId, createBrowserDocumentRef} from '@app/platform/browser/browserDocumentRefs';
import {cast} from '@tests/helpers/cast';
import {createFileSystemFileHandle, FakeIndexedDbFactory, MemoryStorage} from '@tests/unit/app/platform/browserPlatformTestDoubles';

const encode = (text: string) => new TextEncoder().encode(text);
const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const roots: string[] = [];
const repositories: BrowserDocumentStore[] = [];

afterEach(async () => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    try {
        // Releasing ends a stream a failed test left open before the entry's directory closes.
        await Promise.all(repositories.splice(0).flatMap((repo) => repo.openEntries().map((entry) => repo.release(entry.ref))));
    } finally {
        await Promise.all(roots.splice(0).map((root) => rm(root, {recursive: true, force: true})));
    }
});

/** The repository over a store in a temporary directory, through the core's Node port: Node has no origin private file system. */
async function repository() {
    const repo = new BrowserDocumentStore();
    repositories.push(repo);
    const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-repository-'));
    roots.push(root);
    const store = {port: createNodeStorePort(root), publication: browserPublication};
    vi.spyOn(repo, 'stores').mockResolvedValue({durable: store, memory: store});
    return {repo, store};
}

/** A file the person picked, which another program may write too: `disk` holds its bytes and modification time. */
function pickedFile(name: string, text: string) {
    const disk = {bytes: encode(text), lastModified: 100, afterClose: () => {}};
    const file = () => new File([disk.bytes], name, {lastModified: disk.lastModified});
    const handle: FileSystemFileHandle = {
        ...createFileSystemFileHandle({name, getFile: async () => file()}),
        createWritable: async () => {
            const chunks: Uint8Array<ArrayBuffer>[] = [];
            return Object.assign(new WritableStream(), {
                write: async (chunk: FileSystemWriteChunkType) => {
                    if (!(chunk instanceof ArrayBuffer)) {
                        throw new TypeError('The fixture takes ArrayBuffer chunks');
                    }
                    chunks.push(new Uint8Array(chunk));
                },
                close: async () => {
                    disk.bytes = new Uint8Array(await new Blob(chunks).arrayBuffer());
                    disk.lastModified += 1;
                    disk.afterClose();
                },
                abort: async () => {},
                seek: async () => {},
                truncate: async () => {},
            }) satisfies FileSystemWritableFileStream;
        },
    };
    return {disk, handle, file};
}

function gate() {
    let resolve!: () => void;
    const promise = new Promise<void>((done) => {
        resolve = done;
    });
    return {promise, resolve};
}

/** Appends `text` past the revision `token` names, uncommitted, as a native edit does. */
async function stageText(repo: BrowserDocumentStore, ref: string, token: Parameters<BrowserDocumentStore['stageAppend']>[1], text: string) {
    const lease = await repo.stageAppend(ref, token, async (file, base) => {
        await file.writeAt(base, encode(text));
        return base + encode(text).byteLength;
    });
    if (lease === null) {
        throw new Error('Nothing was staged');
    }
    return lease;
}

async function workingDocument(repo: BrowserDocumentStore, text: string) {
    const ref = await repo.createStoredDocument('test.pdf', encode(text), {mimeType: 'application/pdf', kind: 'working'});
    const entry = await repo.requireEntry(ref);
    return {ref, entry, doc: entry.doc!};
}

it('keeps the edits a failed Save committed as the current work and tells every window, through pruning and reopening', async () => {
    const {repo, store} = await repository();
    const {ref, entry, doc} = await workingDocument(repo, 'old bytes');
    await doc.setDrafts(1, {note: 'unsaved note'});
    const events: string[] = [];
    repo.onDocumentRevisionChanged((event) => events.push(`${event.reason} ${event.token}`));
    vi.spyOn(browserPublication, 'publish').mockRejectedValue(new Error('publication failed'));

    const lease = await stageText(repo, ref, repo.tokenOf(entry), ' committed save edits');
    await expect(repo.save(ref, repo.tokenOf(entry), {commit: lease, saveAs: 'download:test.pdf'})).rejects.toThrow('publication failed');
    expect(events).toEqual([`save-sync ${repo.tokenOf(entry)}`]);
    await repo.retainRevisions(ref, []);
    await doc.close();

    const reopened = await openDocument(store, doc.id);
    expect(decode(await reopened.read(0, 100))).toBe('old bytes committed save edits');
    expect(reopened.state().dirty).toBe(true);
    await reopened.close();
});

it("leaves a Save its file's change refused on the revision it committed, so Save As writes the edits once", async () => {
    const {repo} = await repository();
    const picked = pickedFile('picked.pdf', 'base');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    const entry = await repo.requireEntry(working);
    const token = repo.tokenOf(entry);
    const events: string[] = [];
    repo.onDocumentRevisionChanged((event) => events.push(event.token));
    const publish = browserPublication.publish.bind(browserPublication);
    vi.spyOn(browserPublication, 'publish').mockImplementationOnce(async (...args) => {
        picked.disk.bytes = encode('changed elsewhere');
        picked.disk.lastModified = 200;
        return publish(...args);
    });

    const lease = await stageText(repo, working, token, ' new save bytes');
    expect(await repo.save(working, token, {commit: lease})).toEqual({status: 'conflict'});
    const committed = repo.tokenOf(entry);
    expect(committed).not.toBe(token);
    expect(events).toEqual([committed]);
    expect(decode(picked.disk.bytes)).toBe('changed elsewhere');

    const copy = pickedFile('copy.pdf', '');
    rememberFileHandle('copy', copy.handle);
    expect(await repo.save(working, committed, {saveAs: 'handle:copy'})).toMatchObject({status: 'saved'});
    expect(decode(copy.disk.bytes)).toBe('base new save bytes');
});

it('leaves an edit committed before a stale Save in place', async () => {
    const {repo} = await repository();
    const {ref, entry, doc} = await workingDocument(repo, 'old bytes');
    const token = repo.tokenOf(entry);
    const lease = await stageText(repo, ref, token, ' stale save');
    const entered = gate();
    const resume = gate();
    const edit = doc.run(async () => {
        entered.resolve();
        await resume.promise;
        return doc.applyMutation(1, {kind: 'rewrite', source: new Blob(['other committed edit']), drafts: 'keep'});
    });
    await entered.promise;
    const queued = gate();
    const run = doc.run.bind(doc);
    vi.spyOn(doc, 'run').mockImplementation((task) => {
        queued.resolve();
        return run(task);
    });

    const save = repo.save(ref, token, {commit: lease, saveAs: 'download:test.pdf'}).catch(() => undefined);
    await queued.promise;
    resume.resolve();
    await edit;
    await save;
    await repo.retainRevisions(ref, []);

    expect(decode(await repo.read(ref))).toBe('other committed edit');
});

it('refuses to acknowledge a Save when another program wrote the file right after it, so the next Save keeps that write', async () => {
    const {repo} = await repository();
    const picked = pickedFile('picked.pdf', 'base');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    const entry = await repo.requireEntry(working);
    picked.disk.afterClose = () => {
        picked.disk.afterClose = () => {};
        picked.disk.bytes = encode('FOREIGN distinct length edit');
        picked.disk.lastModified += 1;
    };

    const first = await stageText(repo, working, repo.tokenOf(entry), ' EVB B');
    expect(await repo.save(working, repo.tokenOf(entry), {commit: first})).toEqual({status: 'conflict'});
    const next = await stageText(repo, working, repo.tokenOf(entry), ' EVB D next save');
    expect(await repo.save(working, repo.tokenOf(entry), {commit: next})).toEqual({status: 'conflict'});
    expect(decode(picked.disk.bytes)).toBe('FOREIGN distinct length edit');
    expect(decode(await repo.read(working))).toBe('base EVB B EVB D next save');
});

it("hashes the file a Save wrote while it holds the origin's publication lock, so no other Save writes the file meanwhile", async () => {
    const {repo} = await repository();
    const picked = pickedFile('locked.pdf', 'base');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    const entry = await repo.requireEntry(working);
    const publishLockHeld: boolean[] = [];
    let written = false;
    picked.disk.afterClose = () => {
        written = true;
    };
    // Each range read of the written file asks the origin's locks first, while its read is still pending.
    const getFile = picked.handle.getFile.bind(picked.handle);
    picked.handle.getFile = async () => {
        const file = await getFile();
        if (!written) {
            return file;
        }
        const slice = file.slice.bind(file);
        return Object.assign(file, {
            slice: (...range: Parameters<Blob['slice']>) =>
                Object.assign(slice(...range), {
                    async arrayBuffer() {
                        const {held = []} = await navigator.locks.query();
                        publishLockHeld.push(held.some((lock) => lock.name === 'evb-viewer:browser-publish'));
                        return Blob.prototype.arrayBuffer.call(slice(...range));
                    },
                }),
        });
    };

    const lease = await stageText(repo, working, repo.tokenOf(entry), ' saved');
    expect(await repo.save(working, repo.tokenOf(entry), {commit: lease})).toMatchObject({status: 'saved'});
    expect(decode(picked.disk.bytes)).toBe('base saved');
    expect(publishLockHeld).toEqual([true]);
    // The witness recorded for the file is its content's, the same one the revision file itself hashes to.
    expect(entry.doc!.snapshot().baseline).toContain(
        await contentWitness(picked.disk.bytes.byteLength, async (offset, length) => picked.disk.bytes.subarray(offset, offset + length)),
    );
});

it('refuses a streamed document the full browser store cut short, rather than keeping what was left of the stream in memory', async () => {
    const {repo, store} = await repository();
    const memory = {port: createMemoryStorePort(), publication: browserPublication};
    const open = store.port.open.bind(store.port);
    // The browser's store fills up after the first batch reached it.
    const full = {
        ...store.port,
        open: async (path: string) => {
            const file = await open(path);
            let batches = 0;
            return {
                ...file,
                writeAt: async (offset: number, bytes: Uint8Array) => {
                    if (++batches > 1) {
                        throw new DOMException("The browser's storage is full", 'QuotaExceededError');
                    }
                    await file.writeAt(offset, bytes);
                },
            };
        },
    };
    vi.spyOn(repo, 'stores').mockResolvedValue({durable: {port: full, publication: browserPublication}, memory});
    const bytes = new Uint8Array(BROWSER_DOCUMENT_CHUNK_SIZE * 2 + 5).fill(7);
    const stream = new Blob([bytes]).stream();

    await expect(repo.createStoredDocument('streamed.pdf', stream, {mimeType: 'application/pdf'})).rejects.toThrow(
        'A streamed document can be stored only once',
    );
    expect(await memory.port.list('documents')).toEqual([]);
    expect(repo.openEntries()).toEqual([]);
});

function fullDurableRepository(repo: BrowserDocumentStore) {
    const quotaError = new DOMException('No space to publish the PDF', 'QuotaExceededError');
    const durable = {port: createMemoryStorePort(), publication: browserPublication};
    const memory = {port: createMemoryStorePort(), publication: browserPublication};
    const durableCopy = vi.spyOn(durable.port, 'copyIn').mockRejectedValue(quotaError);
    const memoryCopy = vi.spyOn(memory.port, 'copyIn');
    vi.spyOn(repo, 'stores').mockResolvedValue({durable, memory});
    return {quotaError, durableCopy, memoryCopy};
}

it.each(['QuotaExceededError', 'NotReadableError'])(
    'cleans a failed fork and only falls back to memory on storage quota (%s)',
    async (name) => {
        const {repo, store: durable} = await repository();
        const memory = {port: createMemoryStorePort(), publication: browserPublication};
        vi.mocked(repo.stores).mockResolvedValue({durable, memory});
        const {ref, entry} = await workingDocument(repo, 'committed');
        await stageText(repo, ref, repo.tokenOf(entry), ' uncommitted tail');
        const target = createBrowserDocumentRef('fork.pdf');
        const id = browserDocumentRefId(target);
        const fault = new DOMException('Copy interrupted', name);
        durable.port.copyPrefix = async (_from, to) => {
            const partial = await durable.port.open(to);
            await partial.writeAt(0, encode('comm'));
            await partial.close();
            throw fault;
        };
        const copyIn = vi.spyOn(durable.port, 'copyIn').mockRejectedValue(fault);

        const fork = repo.cloneAsWorkingCopy(ref, undefined, target);
        if (name === 'QuotaExceededError') {
            await expect(fork).resolves.toBe(target);
            expect((await repo.requireEntry(target)).memoryOnly).toBe(true);
            expect(decode(await repo.read(target))).toBe('committed');
            expect(copyIn).toHaveBeenCalledOnce();
        } else {
            await expect(fork).rejects.toBe(fault);
            expect(await repo.ensureEntry(target)).toBeNull();
            expect(copyIn).not.toHaveBeenCalled();
        }
        expect(await durable.port.list('documents')).not.toContain(id);
        expect(decode(await repo.read(ref))).toBe('committed');
    },
);

it('propagates QuotaExceededError when createStoredDocument disables memory fallback', async () => {
    const repo = new BrowserDocumentStore();
    repositories.push(repo);
    const {quotaError, durableCopy, memoryCopy} = fullDurableRepository(repo);
    const pdf = new Blob([encode('%PDF-')]);
    const arrayBuffer = vi.spyOn(pdf, 'arrayBuffer');

    await expect(repo.createStoredDocument('output.pdf', pdf, {mimeType: 'application/pdf', memoryFallback: false})).rejects.toBe(
        quotaError,
    );
    expect(durableCopy).toHaveBeenCalledExactlyOnceWith(pdf, expect.any(String));
    expect(memoryCopy).not.toHaveBeenCalled();
    expect(arrayBuffer).not.toHaveBeenCalled();
    expect(repo.openEntries()).toEqual([]);
});

it.each([
    {description: 'an OPFS-backed result', writesFiles: true, size: 5},
    {description: 'a result larger than 2 GiB', writesFiles: false, size: 2 * 1024 ** 3 + 1},
])('fails Scan Cleanup publication on quota exhaustion for $description', async ({writesFiles, size}) => {
    const {quotaError, durableCopy, memoryCopy} = fullDurableRepository(browserDocumentStore);
    const pdf = new Blob([encode('%PDF-')]);
    vi.spyOn(pdf, 'size', 'get').mockReturnValue(size);
    const arrayBuffer = vi.spyOn(pdf, 'arrayBuffer');
    const releaseOutput = vi.fn(async () => undefined);
    const releaseSource = vi.fn();
    vi.spyOn(scanCleanupSources, 'borrowBrowserScanCleanupSource').mockReturnValue(
        cast({opened: Promise.resolve({}), release: releaseSource}),
    );
    vi.spyOn(scanCleanupConversion, 'runBrowserScanCleanupConversion').mockResolvedValue({
        pdf,
        summary: cast({inputPages: 1}),
        release: releaseOutput,
        writesFiles,
    });
    const owner = createBrowserScanCleanupConversionOwner(cast({}));
    const request = cast<IScanCleanupStartRequest>({
        ownerId: 'scan-cleanup-quota-test',
        sourcePdfPath: 'browser://documents/quota-input/input.pdf',
        documentRevision: requireDocumentRevisionToken('drt1:browser:quota-input:1'),
        options: {pageOverrides: {}},
    });
    const terminal = Promise.withResolvers<TScanCleanupJobState>();
    const unsubscribe = owner.onJobState((state) => {
        if (state.status === 'failed' || state.status === 'completed') {
            terminal.resolve(state);
        }
    });
    try {
        const started = await owner.start(request);
        expect(started.started).toBe(true);
        await expect(terminal.promise).resolves.toMatchObject({status: 'failed', error: quotaError.message});
        expect(durableCopy).toHaveBeenCalledExactlyOnceWith(pdf, expect.any(String));
        expect(memoryCopy).not.toHaveBeenCalled();
        expect(arrayBuffer).not.toHaveBeenCalled();
        expect(releaseOutput).toHaveBeenCalledOnce();
        expect(releaseSource).toHaveBeenCalledOnce();
    } finally {
        unsubscribe();
    }
});

it('leaves the document openable with its old bytes when replacing its content fails, and replaces it cleanly otherwise, a file or not', async () => {
    const {repo, store} = await repository();
    const {ref, doc} = await workingDocument(repo, 'old bytes');
    const source = await repo.createStoredDocument('source.pdf', encode('replacement'), {mimeType: 'application/pdf'});
    const writeAtomic = store.port.writeAtomic.bind(store.port);
    const full = vi.spyOn(store.port, 'writeAtomic').mockImplementation(async (path, bytes) => {
        if (path === doc.path('manifest.json')) {
            throw new DOMException('The store is full', 'QuotaExceededError');
        }
        return writeAtomic(path, bytes);
    });

    await expect(repo.replaceContent(ref, source)).rejects.toThrow('full');
    full.mockRestore();
    await doc.close();
    const reopened = await openDocument(store, doc.id);
    expect(decode(await reopened.read(0, 100))).toBe('old bytes');
    await reopened.close();

    const {ref: other, doc: otherDoc} = await workingDocument(repo, 'other old bytes');
    await repo.replaceContent(other, source);
    expect(decode(await repo.read(other))).toBe('replacement');
    expect(otherDoc.state()).toMatchObject({dirty: false, history: []});

    // A stored copy can have a destination, such as a working copy a tab names as its source after a download.
    const picked = pickedFile('picked.pdf', 'picked bytes');
    const withFile = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    await repo.replaceContent(withFile, source);
    expect(decode(await repo.read(withFile))).toBe('replacement');
    expect((await repo.requireEntry(withFile)).doc!.state()).toMatchObject({destination: expect.any(String), dirty: false, history: []});
});

it('#1609 reports a failed IndexedDB handle write while keeping the current session binding', async () => {
    const {fileHandleStore} = await import('@app/platform/browser/browserFileHandleStore');
    const {storeFileHandle, resolveFileHandle} = await import('@app/platform/browser/browserPublication');
    const {BrowserLogger} = await import('@app/utils/browserLogger');
    const warn = vi.spyOn(BrowserLogger, 'warn').mockImplementation(() => undefined);
    const error = vi.spyOn(BrowserLogger, 'error');
    vi.spyOn(fileHandleStore, 'put').mockRejectedValue(new Error('QuotaExceededError injected handle write'));
    const {handle} = pickedFile('handle-write.pdf', 'saved bytes');
    await storeFileHandle('saved-handle-key', handle);
    expect(await resolveFileHandle('saved-handle-key')).toBe(handle);
    const diagnostics = [...warn.mock.calls, ...error.mock.calls]
        .map((args) => JSON.stringify(args, (_key, value: unknown) => (value instanceof Error ? value.message : value)))
        .join('\n');
    expect.soft(diagnostics).toContain('saved-handle-key');
    expect(diagnostics).toContain('QuotaExceededError injected handle write');
});

it('pairs a readable Blob only with the revision whose bytes it holds, even across an edit undone while it was read', async () => {
    const {repo, store} = await repository();
    const {ref, entry} = await workingDocument(repo, 'revision A');
    const revisionA = repo.tokenOf(entry);
    const blobText = async (blob: Blob) => decode(new Uint8Array(await blob.arrayBuffer()));
    // An edit lands as the Blob is read, and is undone before the Blob is handed over.
    const read = store.port.read.bind(store.port);
    vi.spyOn(store.port, 'read').mockImplementationOnce(async (path) => {
        await repo.write(ref, encode('revision B'), {expectedDocumentRevisionToken: revisionA});
        const bytes = await read(path);
        await repo.restoreRevision(ref, revisionA, repo.tokenOf(entry));
        return bytes;
    });

    await expect(repo.readableRevision(ref)).rejects.toMatchObject({code: 'STALE_REVISION'});
    expect(repo.tokenOf(entry)).toBe(revisionA);
    const {blob, token} = await repo.readableRevision(ref);
    expect([await blobText(blob), token]).toEqual(['revision A', revisionA]);
    // Read for a revision the document has left, it refuses too.
    await repo.write(ref, encode('revision C'), {expectedDocumentRevisionToken: revisionA});
    await expect(repo.readableRevision(ref, {token: revisionA})).rejects.toMatchObject({code: 'STALE_REVISION'});
});

it('#1609 explains browser undo refusal when Save could not retain the opened bytes', async () => {
    const {repo, store} = await repository();
    const picked = pickedFile('picked.pdf', 'opened bytes');
    const ref = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    const entry = await repo.requireEntry(ref);
    const opened = repo.tokenOf(entry);
    await repo.write(ref, encode('edited bytes'), {expectedDocumentRevisionToken: opened});
    const copyIn = store.port.copyIn.bind(store.port);
    vi.spyOn(store.port, 'copyIn').mockImplementation((source, target) =>
        target.endsWith('/r1.pdf') ? Promise.reject(new Error('NotReadableError injected opened-byte retention')) : copyIn(source, target),
    );
    expect(await repo.save(ref, repo.tokenOf(entry))).toMatchObject({status: 'saved'});
    expect(decode(picked.disk.bytes)).toBe('edited bytes');
    await expect(repo.restoreRevision(ref, opened, repo.tokenOf(entry))).rejects.toMatchObject({
        code: 'SOURCE_BACKING_UNAVAILABLE',
        message: expect.stringMatching(/opened.*retained.*saved/iu),
    });
});

async function outputDocument(repo: BrowserDocumentStore, text: string) {
    const ref = await repo.createStoredDocument('out.pdf', encode(text), {mimeType: 'application/pdf', kind: 'output'});
    return {ref, doc: (await repo.requireEntry(ref)).doc!};
}

it("stores the bytes the app streams as the document's clean baseline, names no work for recovery, and keeps no buffer it was given", async () => {
    const {repo} = await repository();
    const named = vi.spyOn(repo, 'onDirectoryEdited');
    const {ref, doc} = await outputDocument(repo, '');
    const stream = await repo.writeStream(ref);
    // One buffer longer than a store chunk, refilled by the caller as soon as each write resolves.
    const buffer = new Uint8Array(BROWSER_DOCUMENT_CHUNK_SIZE + 3);
    for (const fill of [1, 2]) {
        await stream.write(buffer.fill(fill));
    }
    buffer.fill(9);
    await stream.close();

    const bytes = await repo.read(ref);
    expect(bytes.byteLength).toBe(2 * buffer.byteLength);
    expect(bytes.findIndex((byte, index) => byte !== (index < buffer.byteLength ? 1 : 2))).toBe(-1);
    expect(doc.state()).toMatchObject({dirty: false, history: []});
    expect(named).not.toHaveBeenCalled();
});

it('keeps the bytes a document had when its stream is aborted or the store fails to take it, and fails the writer with why', async () => {
    const {repo, store} = await repository();
    const {ref, doc} = await outputDocument(repo, 'earlier');
    const aborted = await repo.writeStream(ref);
    await aborted.write(encode('partial'));
    await aborted.abort();
    await expect(aborted.write(encode('more'))).rejects.toMatchObject({name: 'AbortError'});
    await expect(aborted.close()).rejects.toMatchObject({name: 'AbortError'});
    expect(decode(await repo.read(ref))).toBe('earlier');

    const open = store.port.open.bind(store.port);
    const full = vi.spyOn(store.port, 'open').mockImplementation(async (path) => {
        const file = await open(path);
        return {
            ...file,
            writeAt: async () => {
                throw new DOMException("The browser's storage is full", 'QuotaExceededError');
            },
        };
    });
    const failed = await repo.writeStream(ref);
    await expect(failed.write(new Uint8Array(BROWSER_DOCUMENT_CHUNK_SIZE + 1))).rejects.toMatchObject({name: 'QuotaExceededError'});
    await expect(failed.close()).rejects.toMatchObject({name: 'QuotaExceededError'});
    full.mockRestore();
    expect(decode(await repo.read(ref))).toBe('earlier');
    expect(doc.state()).toMatchObject({dirty: false});
});

it('commits a stream whose close began before an abort, and lets the abort wait for the commit', async () => {
    const {repo} = await repository();
    const {ref, doc} = await outputDocument(repo, 'earlier');
    const stream = await repo.writeStream(ref);
    await stream.write(encode('replacement'));
    const closed = stream.close();
    await stream.abort();

    await expect(closed).resolves.toBeUndefined();
    expect(decode(await repo.read(ref))).toBe('replacement');
    expect(doc.state()).toMatchObject({dirty: false});
});

it('removes a document whose stream is still open, ending the stream first', async () => {
    const {repo, store} = await repository();
    const {ref, doc} = await outputDocument(repo, 'earlier');
    const stream = await repo.writeStream(ref);
    await stream.write(encode('partial'));
    // Node has no localStorage for the Recent list `remove` also updates.
    vi.spyOn(repo, 'removeRecentFile').mockResolvedValue(true);

    await repo.remove(ref);
    await expect(stream.close()).rejects.toMatchObject({name: 'AbortError'});
    expect(await store.port.list('documents')).not.toContain(doc.id);
});

it('ends the earlier of two streams started together on one document, so the later one owns it', async () => {
    const {repo} = await repository();
    const {ref, doc} = await outputDocument(repo, 'earlier');
    const [first, second] = await Promise.all([repo.writeStream(ref), repo.writeStream(ref)]);

    await expect(first.write(encode('first'))).rejects.toMatchObject({name: 'AbortError'});
    await second.write(encode('second'));
    await second.close();
    expect(decode(await repo.read(ref))).toBe('second');
    expect(doc.state()).toMatchObject({dirty: false});
});

it('lends the readers of a file in memory one Blob of its current bytes until the file changes, closes or goes', async () => {
    const port = createMemoryStorePort();
    const textOf = async (blob: Blob) => decode(new Uint8Array(await blob.arrayBuffer()));
    const path = 'documents/a/r1.pdf';
    await port.writeAtomic(path, encode('first'));
    const lent = await storeFileBlob(port, path);
    expect(await storeFileBlob(port, path)).toBe(lent);
    expect(await textOf(lent)).toBe('first');

    const file = await port.open(path);
    await file.writeAt(5, encode(' second'));
    const written = await storeFileBlob(port, path);
    expect(written).not.toBe(lent);
    expect(await storeFileBlob(port, path)).toBe(written);
    expect([await textOf(written), await textOf(lent)]).toEqual(['first second', 'first']);

    await file.truncate(5);
    const truncated = await storeFileBlob(port, path);
    expect(truncated).not.toBe(written);
    expect(await storeFileBlob(port, path)).toBe(truncated);
    expect(await textOf(truncated)).toBe('first');

    // A closed revision, kept for undo, holds no Blob; read again, it lends its bytes anew.
    await file.close();
    const reread = await storeFileBlob(port, path);
    expect(reread).not.toBe(truncated);
    expect(await textOf(reread)).toBe('first');

    await port.writeAtomic(path, encode('replaced'));
    const replaced = await storeFileBlob(port, path);
    expect(replaced).not.toBe(reread);
    expect(await textOf(replaced)).toBe('replaced');

    await port.remove('documents/a');
    await expect(storeFileBlob(port, path)).rejects.toMatchObject({name: 'NotFoundError'});
});

it('rejects default baseline-checked stageAppend on externally replaced picked files without committing foreign revision 1:s', async () => {
    const {repo, store} = await repository();
    const picked = pickedFile('external-change.pdf', '%PDF-1.7 original');
    const sourceRef = await repo.registerFile(picked.file(), {saveHandle: picked.handle});
    const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
    const entry = await repo.requireEntry(workingRef);
    const docId = entry.doc!.id;
    const tokenA = repo.tokenOf(entry);

    // Replace the picked file externally before the working copy has private bytes.
    picked.disk.bytes = encode('%PDF-1.7 replacement');
    picked.disk.lastModified = 200;

    // Default (baseline-checked) stageAppend must reject without materializing `:1:s`.
    await expect(
        repo.stageAppend(workingRef, tokenA, async (file, base) => {
            await file.writeAt(base, encode(' +rotate'));
            return base + 8;
        }),
    ).rejects.toMatchObject({name: 'BrowserDocumentSourceChangedError'});

    expect(entry.doc!.state().current).toBeNull();
    expect(repo.tokenOf(entry)).toBe(tokenA);

    // Reloading from disk must still see no materialized foreign revision.
    await entry.doc!.close();
    const reopened = await openDocument(store, docId);
    expect(reopened.state().current).toBeNull();
    expect(reopened.state().dirty).toBe(false);
    await reopened.close();
});

/** An origin private file system in memory, as `navigator.storage.getDirectory` returns it. */
class MemoryDirectory {
    public readonly kind = 'directory';
    public readonly entries = new Map<string, MemoryDirectory | MemoryFile>();
    public constructor(public readonly name: string) {}
    public async getDirectoryHandle(name: string, options: {create?: boolean} = {}) {
        return this.entry(name, options.create, () => new MemoryDirectory(name));
    }
    public async getFileHandle(name: string, options: {create?: boolean} = {}) {
        return this.entry(name, options.create, () => new MemoryFile(name));
    }
    public async removeEntry(name: string) {
        if (!this.entries.delete(name)) {
            throw new DOMException(name, 'NotFoundError');
        }
    }
    public async *values() {
        yield* [...this.entries.values()];
    }
    private entry<T extends MemoryDirectory | MemoryFile>(name: string, create: boolean | undefined, make: () => T) {
        const known = this.entries.get(name) as T | undefined;
        if (!known && !create) {
            throw new DOMException(name, 'NotFoundError');
        }
        const entry = known ?? make();
        this.entries.set(name, entry);
        return entry;
    }
}

class MemoryFile {
    public readonly kind = 'file';
    public bytes = new Uint8Array();
    public constructor(public readonly name: string) {}
    public async getFile() {
        return new File([this.bytes], this.name);
    }
    public async createWritable() {
        const chunks: Uint8Array[] = [];
        return new WritableStream<Uint8Array>({
            write: (chunk) => void chunks.push(chunk),
            close: async () => {
                this.bytes = new Uint8Array(await new Blob(chunks as BlobPart[]).arrayBuffer());
            },
        });
    }
}

/** A browser on `userAgent` whose picked file's read permission is `permission.state`, as its tabs leave it. */
function pickedFileBrowser(userAgent: string) {
    const origin = new MemoryDirectory('');
    vi.stubGlobal('indexedDB', new FakeIndexedDbFactory());
    const localStorage = new MemoryStorage();
    vi.stubGlobal('localStorage', localStorage);
    vi.stubGlobal('window', {localStorage});
    vi.stubGlobal(
        'FileSystemFileHandle',
        class {
            public createWritable() {}
        },
    );
    vi.stubGlobal('navigator', {userAgent, locks: navigator.locks, storage: {getDirectory: async () => origin}});
    const picked = pickedFile('picked.pdf', 'opened bytes');
    const permission = {state: 'granted' as PermissionState, asks: 0};
    Object.assign(picked.handle, {
        queryPermission: async () => permission.state,
        requestPermission: async () => {
            permission.asks += 1;
            permission.state = 'granted';
            return permission.state;
        },
    });
    const copies = () => origin.entries.get('picked-file-copies') as MemoryDirectory | undefined;
    /** What the copies hold, once their writes committed. */
    const copiedTexts = () =>
        [...(copies()?.entries.values() ?? [])]
            .flatMap((file) => [...(file as MemoryDirectory).entries.values()].map((copy) => decode((copy as MemoryFile).bytes)))
            .sort();
    return {picked, permission, copies, copiedTexts};
}

const ANDROID_CHROME =
    'Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/153.0.0.0 Mobile Safari/537.36';

it('reopens a picked file whose read permission ended with its tabs from its copy on Android, and reads the file once it may', async () => {
    const {picked, permission, copies, copiedTexts} = pickedFileBrowser(ANDROID_CHROME);
    const {repo: first} = await repository();
    const ref = await first.registerFile(picked.file(), {saveHandle: picked.handle});
    await first.getDocumentRevision(ref);
    await vi.waitFor(() => expect(copiedTexts()).toEqual(['opened bytes']));
    await first.release(ref);

    // A new session: Chrome forgot the permission, and another program then changed the file.
    permission.state = 'prompt';
    Object.assign(picked.disk, {bytes: encode('changed bytes'), lastModified: 200});
    const {repo: second} = await repository();
    const reopened = await second.requireEntry(ref);
    expect(permission.asks).toBe(0);
    expect(decode(await second.readRange(ref, 0, 100))).toBe('opened bytes');
    const copyToken = second.tokenOf(reopened);
    // The open document reads the copy, so leaving Recent Files keeps it.
    await second.removeRecentFile(ref);
    expect(copies()?.entries.size).toBe(1);

    // Asking for the file, as a Save does, lets the document read the file itself, and it sees the change.
    permission.state = 'granted';
    await second.getDocumentRevision(ref);
    expect(second.tokenOf(reopened)).not.toBe(copyToken);
    expect(decode(await second.readRange(ref, 0, 100))).toBe('changed bytes');
});

it('asks for a picked file whose read permission ended where the browser keeps no copies', async () => {
    const {picked, permission, copies} = pickedFileBrowser('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/153.0.0.0');
    const {repo: first} = await repository();
    const ref = await first.registerFile(picked.file(), {saveHandle: picked.handle});
    await first.getDocumentRevision(ref);
    await first.release(ref);

    permission.state = 'prompt';
    const {repo: second} = await repository();
    await second.requireEntry(ref);
    expect(permission.asks).toBe(1);
    expect(copies()).toBeUndefined();
});

it('drops the copy of a picked file that leaves Recent Files on Android', async () => {
    const {picked, copies, copiedTexts} = pickedFileBrowser(ANDROID_CHROME);
    const {repo} = await repository();
    const ref = await repo.registerFile(picked.file(), {saveHandle: picked.handle});
    await repo.getDocumentRevision(ref);
    await vi.waitFor(() => expect(copiedTexts()).toEqual(['opened bytes']));
    await repo.release(ref);

    await repo.removeRecentFile(ref);
    expect(copies()?.entries.size).toBe(0);
});

it('builds a Save As of a document reopened from its copy on the file as it is now, asking to read it', async () => {
    const {picked, permission} = pickedFileBrowser(ANDROID_CHROME);
    const {repo} = await repository();
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), {saveHandle: picked.handle}));
    await repo.getDocumentRevision(working);
    await repo.release(working);

    permission.state = 'prompt';
    Object.assign(picked.disk, {bytes: encode('changed bytes'), lastModified: 200});
    const reopened = await repo.requireEntry(working);
    expect(permission.asks).toBe(0);
    let base = -1;
    await repo.stageAppend(
        working,
        repo.tokenOf(reopened),
        async (_file, at) => {
            base = at;
            return null;
        },
        {allowForeignBase: true},
    );
    expect(permission.asks).toBe(1);
    expect(base).toBe(encode('changed bytes').byteLength);
});

it('keeps the copies of two picked files that open together on Android, before either reaches Recent Files', async () => {
    const {picked, copiedTexts} = pickedFileBrowser(ANDROID_CHROME);
    const other = pickedFile('other.pdf', 'other bytes');
    const {repo} = await repository();
    const refs = await Promise.all([
        repo.registerFile(picked.file(), {saveHandle: picked.handle}),
        repo.registerFile(other.file(), {saveHandle: other.handle}),
    ]);
    await Promise.all(refs.map((ref) => repo.getDocumentRevision(ref)));
    await vi.waitFor(() => expect(copiedTexts()).toEqual(['opened bytes', 'other bytes']));
});

it('releases a memory-only source and its stored bytes on last close while keeping shared, opening, durable and adopted sources alive', async () => {
    const localStorage = new MemoryStorage();
    vi.stubGlobal('window', {localStorage});
    const repo = new BrowserDocumentStore();
    repositories.push(repo);
    const memory = {port: createMemoryStorePort(), publication: browserPublication};
    vi.spyOn(repo, 'stores').mockResolvedValue({durable: null, memory});

    // Repeated register/open/unload/close cycles leave neither entries nor memory-port directories behind.
    for (let index = 1; index <= 4; index += 1) {
        const source = await repo.registerFile(new File([encode(`doc-${index}`)], `drop-${index}.pdf`, {type: 'application/pdf'}));
        const working = await repo.cloneAsWorkingCopy(source);
        // Open-time unload must keep the memory-only source readable for the live working copy.
        repo.unload(source);
        expect(decode(await repo.read(source))).toBe(`doc-${index}`);
        expect(decode(await repo.read(working))).toBe(`doc-${index}`);

        await expect(repo.cleanupDetachedDocument(working)).resolves.toBe(true);
        await expect(repo.cleanupDetachedDocument(source)).resolves.toBe(true);
        expect(repo.openEntries()).toEqual([]);
        expect(await repo.exists(source)).toBe(false);
        expect(await memory.port.list('documents')).toEqual([]);
        await expect(repo.read(source)).rejects.toThrow();
    }

    // Two working copies sharing one memory-only source keep it alive until the last owner closes.
    const shared = await repo.registerFile(new File([encode('shared-base')], 'shared.pdf', {type: 'application/pdf'}));
    const first = await repo.cloneAsWorkingCopy(shared);
    const second = await repo.cloneAsWorkingCopy(shared);
    repo.unload(shared);

    await expect(repo.cleanupDetachedDocument(first)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(shared)).resolves.toBe(false);
    expect(decode(await repo.read(shared))).toBe('shared-base');
    expect(decode(await repo.read(second))).toBe('shared-base');

    // The remaining working copy stays editable and saveable.
    const secondEntry = await repo.requireEntry(second);
    await repo.write(second, encode('shared-edited'), {expectedDocumentRevisionToken: repo.tokenOf(secondEntry)});
    const saved = pickedFile('saved.pdf', '');
    rememberFileHandle('shared-save', saved.handle);
    expect(await repo.save(second, repo.tokenOf(secondEntry), {saveAs: 'handle:shared-save'})).toMatchObject({status: 'saved'});
    expect(decode(saved.disk.bytes)).toBe('shared-edited');

    // A concurrent open referencing the source prevents cleanup during the overlap window.
    const openEntered = gate();
    const openProceed = gate();
    const concurrentOpen = repo.withPendingOpen([shared], async () => {
        openEntered.resolve();
        await openProceed.promise;
        return repo.cloneAsWorkingCopy(shared);
    });
    await openEntered.promise;
    await expect(repo.cleanupDetachedDocument(second)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(shared)).resolves.toBe(false);
    expect(decode(await repo.read(shared))).toBe('shared-base');

    openProceed.resolve();
    const third = await concurrentOpen;
    expect(decode(await repo.read(third))).toBe('shared-base');

    // Closing the final working copy removes the memory-only source and its memory-store bytes.
    await expect(repo.cleanupDetachedDocument(third)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(shared)).resolves.toBe(true);
    expect(repo.openEntries()).toEqual([]);
    expect(await memory.port.list('documents')).toEqual([]);

    // Closing the last working copy during a second open that rejects must still
    // release the memory-only source once the failed open settles.
    const failSource = await repo.registerFile(new File([encode('fail-open-base')], 'fail-open.pdf', {type: 'application/pdf'}));
    const failWorking = await repo.cloneAsWorkingCopy(failSource);
    const failEntered = gate();
    const failRelease = gate();
    const failingOpen = repo.withPendingOpen([failSource], async () => {
        failEntered.resolve();
        await failRelease.promise;
        throw new Error('abandoned second open');
    });
    await failEntered.promise;
    await expect(repo.cleanupDetachedDocument(failWorking)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(failSource)).resolves.toBe(false);
    failRelease.resolve();
    await expect(failingOpen).rejects.toThrow('abandoned second open');
    expect(repo.openEntries()).toEqual([]);
    expect(await memory.port.list('documents')).toEqual([]);

    // Keeping the source for a password retry during a concurrent close retains it until unlocked or cleaned up.
    const retrySource = await repo.registerFile(new File([encode('retry-base')], 'retry.pdf', {type: 'application/pdf'}));
    const retryWorking = await repo.cloneAsWorkingCopy(retrySource);
    const retryEntered = gate();
    const retryRelease = gate();
    const passwordOpen = repo.withPendingOpen(
        [retrySource],
        async () => {
            retryEntered.resolve();
            await retryRelease.promise;
            return {kind: 'pdf-needs-password' as const};
        },
        (result) => result?.kind === 'pdf-needs-password',
    );
    await retryEntered.promise;
    await expect(repo.cleanupDetachedDocument(retryWorking)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(retrySource)).resolves.toBe(false);
    retryRelease.resolve();
    await expect(passwordOpen).resolves.toEqual({kind: 'pdf-needs-password'});
    expect(decode(await repo.read(retrySource))).toBe('retry-base');
    await expect(repo.cleanupDetachedDocument(retrySource)).resolves.toBe(true);
    expect(await memory.port.list('documents')).toEqual([]);

    // Save As / handle adoption clears memoryOnly so closing the working copy keeps the durable handle-backed source.
    const adopted = await repo.registerFile(new File([encode('adopt-me')], 'adopt.pdf', {type: 'application/pdf'}));
    const adoptedWorking = await repo.cloneAsWorkingCopy(adopted);
    const adoptedDisk = pickedFile('adopted.pdf', 'adopt-me');
    await repo.replaceWithHandleBackedDocument(adopted, {
        fileSize: adoptedDisk.disk.bytes.byteLength,
        saveHandle: adoptedDisk.handle,
        saveName: 'adopted.pdf',
    });
    await expect(repo.cleanupDetachedDocument(adoptedWorking)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(adopted)).resolves.toBe(false);
    expect(decode(await repo.read(adopted))).toBe('adopt-me');

    // Durable store sources keep their lifetime across last close.
    const {repo: durableRepo, store: durableStore} = await repository();
    vi.spyOn(durableRepo, 'stores').mockResolvedValue({
        durable: durableStore,
        memory: {port: createMemoryStorePort(), publication: browserPublication},
    });
    const durableSource = await durableRepo.registerFile(new File([encode('durable-doc')], 'durable.pdf', {type: 'application/pdf'}));
    const durableWorking = await durableRepo.cloneAsWorkingCopy(durableSource);
    await expect(durableRepo.cleanupDetachedDocument(durableWorking)).resolves.toBe(true);
    await expect(durableRepo.cleanupDetachedDocument(durableSource)).resolves.toBe(false);
    expect(decode(await durableRepo.read(durableSource))).toBe('durable-doc');
});
