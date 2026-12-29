import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import {
    BrowserDocumentSourceChangedError,
    BrowserDocumentStore,
    browserDocumentLockName,
} from '@app/platform/browser/browserDocumentRepository';
import { holdBrowserLock } from '@app/platform/browser/runBrowserLock';
import { browserPublication, fileFact, rememberFileHandle } from '@app/platform/browser/browserPublication';
import { openDocument } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { BROWSER_DOCUMENT_CHUNK_SIZE } from '@app/platform/browser/browserDocumentConstants';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import * as browserStorePort from '@app/platform/browser/browserStorePort';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { browserDocumentRefId, createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { createFileSystemFileHandle, FakeIndexedDbFactory, MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';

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
        await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
    }
});

/** The repository over a store in a temporary directory, through the core's Node port: Node has no origin private file system. */
async function repository(options?: { baselineVerificationTimeoutMs?: number }) {
    const repo = new BrowserDocumentStore(undefined, undefined, options);
    repositories.push(repo);
    const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-repository-'));
    roots.push(root);
    const store = { port: createNodeStorePort(root), publication: browserPublication };
    vi.spyOn(repo, 'stores').mockResolvedValue({ durable: store, memory: store });
    return { repo, store };
}

/** A file the person picked, which another program may write too: `disk` holds its bytes and modification time. */
function pickedFile(name: string, text: string) {
    const disk = { bytes: encode(text), lastModified: 100, afterClose: () => {} };
    const file = () => new File([disk.bytes], name, { lastModified: disk.lastModified });
    const handle: FileSystemFileHandle = {
        ...createFileSystemFileHandle({ name, getFile: async () => file() }),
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
    return { disk, handle, file };
}

function gate() {
    let resolve!: () => void;
    const promise = new Promise<void>((done) => {
        resolve = done;
    });
    return { promise, resolve };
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
    const ref = await repo.createStoredDocument('test.pdf', encode(text), { mimeType: 'application/pdf', kind: 'working' });
    const entry = await repo.requireEntry(ref);
    return { ref, entry, doc: entry.doc! };
}

it('keeps the edits a failed Save committed as the current work and tells every window, through pruning and reopening', async () => {
    const { repo, store } = await repository();
    const { ref, entry, doc } = await workingDocument(repo, 'old bytes');
    await doc.setDrafts(1, { note: 'unsaved note' });
    const events: string[] = [];
    repo.onDocumentRevisionChanged((event) => events.push(`${event.reason} ${event.token}`));
    vi.spyOn(browserPublication, 'publish').mockRejectedValue(new Error('publication failed'));

    const lease = await stageText(repo, ref, repo.tokenOf(entry), ' committed save edits');
    await expect(repo.save(ref, repo.tokenOf(entry), { commit: lease, saveAs: 'download:test.pdf' })).rejects.toThrow('publication failed');
    expect(events).toEqual([`save-sync ${repo.tokenOf(entry)}`]);
    await repo.retainRevisions(ref, []);
    await doc.close();

    const reopened = await openDocument(store, doc.id);
    expect(decode(await reopened.read(0, 100))).toBe('old bytes committed save edits');
    expect(reopened.state().dirty).toBe(true);
    await reopened.close();
});

it("leaves a Save its file's change refused on the revision it committed, so Save As writes the edits once", async () => {
    const { repo } = await repository();
    const picked = pickedFile('picked.pdf', 'base');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    const entry = await repo.requireEntry(working);
    const token = repo.tokenOf(entry);
    const events: string[] = [];
    repo.onDocumentRevisionChanged((event) => events.push(event.token));
    const publish = browserPublication.publish.bind(browserPublication);
    let atPublish: string[] | undefined;
    vi.spyOn(browserPublication, 'publish').mockImplementationOnce(async (...args) => {
        atPublish = [...events];
        picked.disk.bytes = encode('changed elsewhere');
        picked.disk.lastModified = 200;
        return publish(...args);
    });

    const lease = await stageText(repo, working, token, ' new save bytes');
    expect(await repo.save(working, token, { commit: lease })).toEqual({ status: 'conflict' });
    const committed = repo.tokenOf(entry);
    expect(committed).not.toBe(token);
    expect(atPublish).toEqual([committed]);
    expect(events).toEqual([committed]);
    expect(decode(picked.disk.bytes)).toBe('changed elsewhere');

    const copy = pickedFile('copy.pdf', '');
    rememberFileHandle('copy', copy.handle);
    expect(await repo.save(working, committed, { saveAs: 'handle:copy' })).toMatchObject({ status: 'saved' });
    expect(decode(copy.disk.bytes)).toBe('base new save bytes');
});

it('leaves an edit committed before a stale Save in place and refuses without publishing', async () => {
    const { repo } = await repository();
    const { ref, entry, doc } = await workingDocument(repo, 'old bytes');
    const token = repo.tokenOf(entry);
    const lease = await stageText(repo, ref, token, ' stale save');
    const publishSpy = vi.spyOn(browserPublication, 'publish');
    const entered = gate();
    const resume = gate();
    const edit = doc.run(async () => {
        entered.resolve();
        await resume.promise;
        return doc.applyMutation(1, { kind: 'rewrite', source: new Blob(['other committed edit']), drafts: 'keep' });
    });
    await entered.promise;
    const queued = gate();
    const run = doc.run.bind(doc);
    vi.spyOn(doc, 'run').mockImplementation((task) => {
        queued.resolve();
        return run(task);
    });

    const save = repo.save(ref, token, { commit: lease, saveAs: 'download:test.pdf' });
    await queued.promise;
    resume.resolve();
    await edit;
    await expect(save).rejects.toMatchObject({ code: 'STALE_REVISION' });
    expect(publishSpy).not.toHaveBeenCalled();
    await repo.retainRevisions(ref, []);

    expect(decode(await repo.read(ref))).toBe('other committed edit');
    expect(repo.tokenOf(entry)).not.toBe(token);

    // Handle-backed stale Save must also reject without touching the handle or publishing.
    const picked = pickedFile('stale-handle.pdf', 'disk original');
    const handleWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    const handleEntry = await repo.requireEntry(handleWorking);
    const staleToken = repo.tokenOf(handleEntry);
    const staleLease = await stageText(repo, handleWorking, staleToken, ' stale');
    const createWritable = vi.spyOn(picked.handle, 'createWritable');
    await handleEntry.doc!.run(() =>
        handleEntry.doc!.applyMutation(1, { kind: 'rewrite', source: new Blob(['newer work']), drafts: 'keep' }),
    );
    await expect(repo.save(handleWorking, staleToken, { commit: staleLease })).rejects.toMatchObject({ code: 'STALE_REVISION' });
    expect(publishSpy).not.toHaveBeenCalled();
    expect(createWritable).not.toHaveBeenCalled();
    expect(decode(picked.disk.bytes)).toBe('disk original');
    expect(decode(await repo.read(handleWorking))).toBe('newer work');
});

it('refuses to acknowledge a Save when another program wrote the file right after it, so the next Save keeps that write', async () => {
    const { repo } = await repository();
    const picked = pickedFile('picked.pdf', 'base');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    const entry = await repo.requireEntry(working);
    picked.disk.afterClose = () => {
        picked.disk.afterClose = () => {};
        picked.disk.bytes = encode('FOREIGN distinct length edit');
        picked.disk.lastModified += 1;
    };

    const first = await stageText(repo, working, repo.tokenOf(entry), ' EVB B');
    expect(await repo.save(working, repo.tokenOf(entry), { commit: first })).toEqual({ status: 'conflict' });
    const next = await stageText(repo, working, repo.tokenOf(entry), ' EVB D next save');
    expect(await repo.save(working, repo.tokenOf(entry), { commit: next })).toEqual({ status: 'conflict' });
    expect(decode(picked.disk.bytes)).toBe('FOREIGN distinct length edit');
    expect(decode(await repo.read(working))).toBe('base EVB B EVB D next save');
});

it('refuses a streamed document the full browser store cut short, rather than keeping what was left of the stream in memory', async () => {
    const { repo, store } = await repository();
    const memory = { port: createMemoryStorePort(), publication: browserPublication };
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
    vi.spyOn(repo, 'stores').mockResolvedValue({ durable: { port: full, publication: browserPublication }, memory });
    const bytes = new Uint8Array(BROWSER_DOCUMENT_CHUNK_SIZE * 2 + 5).fill(7);
    const stream = new Blob([bytes]).stream();

    await expect(repo.createStoredDocument('streamed.pdf', stream, { mimeType: 'application/pdf' })).rejects.toThrow(
        'A streamed document can be stored only once',
    );
    expect(await memory.port.list('documents')).toEqual([]);
    expect(repo.openEntries()).toEqual([]);
});

it.each(['QuotaExceededError', 'NotReadableError'])(
    'cleans a failed fork and only falls back to memory on storage quota (%s)',
    async (name) => {
        const { repo, store: durable } = await repository();
        const memory = { port: createMemoryStorePort(), publication: browserPublication };
        vi.mocked(repo.stores).mockResolvedValue({ durable, memory });
        const { ref, entry } = await workingDocument(repo, 'committed');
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

function fullDurableRepository(repo: BrowserDocumentStore) {
    const quotaError = new DOMException('No space to publish the PDF', 'QuotaExceededError');
    const durable = { port: createMemoryStorePort(), publication: browserPublication };
    const memory = { port: createMemoryStorePort(), publication: browserPublication };
    const durableCopy = vi.spyOn(durable.port, 'copyIn').mockRejectedValue(quotaError);
    const memoryCopy = vi.spyOn(memory.port, 'copyIn');
    vi.spyOn(repo, 'stores').mockResolvedValue({ durable, memory });
    return { quotaError, durableCopy, memoryCopy };
}

it('propagates QuotaExceededError when createStoredDocument disables memory fallback', async () => {
    const repo = new BrowserDocumentStore();
    repositories.push(repo);
    const { quotaError, durableCopy, memoryCopy } = fullDurableRepository(repo);
    const pdf = new Blob([encode('%PDF-')]);
    const arrayBuffer = vi.spyOn(pdf, 'arrayBuffer');

    await expect(repo.createStoredDocument('output.pdf', pdf, { mimeType: 'application/pdf', memoryFallback: false })).rejects.toBe(
        quotaError,
    );
    expect(durableCopy).toHaveBeenCalledExactlyOnceWith(pdf, expect.any(String), true);
    expect(memoryCopy).not.toHaveBeenCalled();
    expect(arrayBuffer).not.toHaveBeenCalled();
    expect(repo.openEntries()).toEqual([]);
});

it('leaves the document openable with its old bytes when replacing its content fails, and replaces it cleanly otherwise, a file or not', async () => {
    const { repo, store } = await repository();
    const { ref, doc } = await workingDocument(repo, 'old bytes');
    const source = await repo.createStoredDocument('source.pdf', encode('replacement'), { mimeType: 'application/pdf' });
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

    const { ref: other, doc: otherDoc } = await workingDocument(repo, 'other old bytes');
    await repo.replaceContent(other, source);
    expect(decode(await repo.read(other))).toBe('replacement');
    expect(otherDoc.state()).toMatchObject({ dirty: false, history: [] });

    // A stored copy can have a destination, such as a working copy a tab names as its source after a download.
    const picked = pickedFile('picked.pdf', 'picked bytes');
    const withFile = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    await repo.replaceContent(withFile, source);
    expect(decode(await repo.read(withFile))).toBe('replacement');
    expect((await repo.requireEntry(withFile)).doc!.state()).toMatchObject({ destination: expect.any(String), dirty: false, history: [] });
});

it('pairs a readable Blob only with the revision whose bytes it holds, even across an edit undone while it was read', async () => {
    const { repo, store } = await repository();
    const { ref, entry } = await workingDocument(repo, 'revision A');
    const revisionA = repo.tokenOf(entry);
    const blobText = async (blob: Blob) => decode(new Uint8Array(await blob.arrayBuffer()));
    // An edit lands as the Blob is read, and is undone before the Blob is handed over.
    const read = store.port.read.bind(store.port);
    vi.spyOn(store.port, 'read').mockImplementationOnce(async (path) => {
        await repo.write(ref, encode('revision B'), { expectedDocumentRevisionToken: revisionA });
        const bytes = await read(path);
        await repo.restoreRevision(ref, revisionA, repo.tokenOf(entry));
        return bytes;
    });

    await expect(repo.readableRevision(ref)).rejects.toMatchObject({ code: 'STALE_REVISION' });
    expect(repo.tokenOf(entry)).toBe(revisionA);
    const { blob, token } = await repo.readableRevision(ref);
    expect([await blobText(blob), token]).toEqual(['revision A', revisionA]);
    // Read for a revision the document has left, it refuses too.
    await repo.write(ref, encode('revision C'), { expectedDocumentRevisionToken: revisionA });
    await expect(repo.readableRevision(ref, { token: revisionA })).rejects.toMatchObject({ code: 'STALE_REVISION' });
});

it('#1609 explains browser undo refusal when Save could not retain the opened bytes', async () => {
    const { repo, store } = await repository();
    const picked = pickedFile('picked.pdf', 'opened bytes');
    const ref = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    const entry = await repo.requireEntry(ref);
    const opened = repo.tokenOf(entry);
    await repo.write(ref, encode('edited bytes'), { expectedDocumentRevisionToken: opened });
    const copyIn = store.port.copyIn.bind(store.port);
    vi.spyOn(store.port, 'copyIn').mockImplementation((source, target) =>
        target.endsWith('/r1.pdf') ? Promise.reject(new Error('NotReadableError injected opened-byte retention')) : copyIn(source, target),
    );
    expect(await repo.save(ref, repo.tokenOf(entry))).toMatchObject({ status: 'saved' });
    expect(decode(picked.disk.bytes)).toBe('edited bytes');
    await expect(repo.restoreRevision(ref, opened, repo.tokenOf(entry))).rejects.toMatchObject({
        code: 'SOURCE_BACKING_UNAVAILABLE',
        message: expect.stringMatching(/opened.*retained.*saved/iu),
    });
});

async function outputDocument(repo: BrowserDocumentStore, text: string) {
    const ref = await repo.createStoredDocument('out.pdf', encode(text), { mimeType: 'application/pdf', kind: 'output' });
    return { ref, doc: (await repo.requireEntry(ref)).doc! };
}

it("stores the bytes the app streams as the document's clean baseline, names no work for recovery, and keeps no buffer it was given", async () => {
    const { repo } = await repository();
    const named = vi.spyOn(repo, 'onDirectoryEdited');
    const { ref, doc } = await outputDocument(repo, '');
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
    expect(doc.state()).toMatchObject({ dirty: false, history: [] });
    expect(named).not.toHaveBeenCalled();
});

it('keeps the bytes a document had when its stream is aborted or the store fails to take it, and fails the writer with why', async () => {
    const { repo, store } = await repository();
    const { ref, doc } = await outputDocument(repo, 'earlier');
    const aborted = await repo.writeStream(ref);
    await aborted.write(encode('partial'));
    await aborted.abort();
    await expect(aborted.write(encode('more'))).rejects.toMatchObject({ name: 'AbortError' });
    await expect(aborted.close()).rejects.toMatchObject({ name: 'AbortError' });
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
    await expect(failed.write(new Uint8Array(BROWSER_DOCUMENT_CHUNK_SIZE + 1))).rejects.toMatchObject({ name: 'QuotaExceededError' });
    await expect(failed.close()).rejects.toMatchObject({ name: 'QuotaExceededError' });
    full.mockRestore();
    expect(decode(await repo.read(ref))).toBe('earlier');
    expect(doc.state()).toMatchObject({ dirty: false });
});

it('commits a stream whose close began before an abort, and lets the abort wait for the commit', async () => {
    const { repo } = await repository();
    const { ref, doc } = await outputDocument(repo, 'earlier');
    const stream = await repo.writeStream(ref);
    await stream.write(encode('replacement'));
    const closed = stream.close();
    await stream.abort();

    await expect(closed).resolves.toBeUndefined();
    expect(decode(await repo.read(ref))).toBe('replacement');
    expect(doc.state()).toMatchObject({ dirty: false });
});

it('ends the earlier of two streams started together on one document, so the later one owns it', async () => {
    const { repo } = await repository();
    const { ref, doc } = await outputDocument(repo, 'earlier');
    const [first, second] = await Promise.all([repo.writeStream(ref), repo.writeStream(ref)]);

    await expect(first.write(encode('first'))).rejects.toMatchObject({ name: 'AbortError' });
    await second.write(encode('second'));
    await second.close();
    expect(decode(await repo.read(ref))).toBe('second');
    expect(doc.state()).toMatchObject({ dirty: false });
});

it('rejects default baseline-checked stageAppend on externally replaced picked files without committing foreign revision 1:s', async () => {
    const { repo, store } = await repository();
    const picked = pickedFile('external-change.pdf', '%PDF-1.7 original');
    const sourceRef = await repo.registerFile(picked.file(), { saveHandle: picked.handle });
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
    ).rejects.toMatchObject({ name: 'BrowserDocumentSourceChangedError' });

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
    public readonly name: string;

    public constructor(name: string) {
        this.name = name;
    }
    public async getDirectoryHandle(name: string, options: { create?: boolean } = {}) {
        return this.entry(name, options.create, () => new MemoryDirectory(name));
    }
    public async getFileHandle(name: string, options: { create?: boolean } = {}) {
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
    public readonly name: string;

    public constructor(name: string) {
        this.name = name;
    }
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
    vi.stubGlobal('window', { localStorage });
    vi.stubGlobal(
        'FileSystemFileHandle',
        class {
            public createWritable() {}
        },
    );
    vi.stubGlobal('navigator', { userAgent, locks: navigator.locks, storage: { getDirectory: async () => origin } });
    const picked = pickedFile('picked.pdf', 'opened bytes');
    const permission = { state: 'granted' as PermissionState, asks: 0 };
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
    return { picked, permission, copies, copiedTexts };
}

const ANDROID_CHROME =
    'Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/153.0.0.0 Mobile Safari/537.36';

it('reopens a picked file whose read permission ended with its tabs from its copy on Android, and reads the file once it may', async () => {
    const { picked, permission, copies, copiedTexts } = pickedFileBrowser(ANDROID_CHROME);
    const { repo: first } = await repository();
    const ref = await first.registerFile(picked.file(), { saveHandle: picked.handle });
    await first.getDocumentRevision(ref);
    await vi.waitFor(() => expect(copiedTexts()).toEqual(['opened bytes']));
    await first.release(ref);

    // A new session: Chrome forgot the permission, and another program then changed the file.
    permission.state = 'prompt';
    Object.assign(picked.disk, { bytes: encode('changed bytes'), lastModified: 200 });
    const { repo: second } = await repository();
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

it('builds a Save As of a document reopened from its copy on the file as it is now, asking to read it', async () => {
    const { picked, permission } = pickedFileBrowser(ANDROID_CHROME);
    const { repo } = await repository();
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    await repo.getDocumentRevision(working);
    await repo.release(working);

    permission.state = 'prompt';
    Object.assign(picked.disk, { bytes: encode('changed bytes'), lastModified: 200 });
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
        { allowForeignBase: true },
    );
    expect(permission.asks).toBe(1);
    expect(base).toBe(encode('changed bytes').byteLength);

    // Without a local copy, a denied restore must leave nothing registered so another owner can take the lock
    // and a retry cannot write drafts until that owner releases.
    vi.unstubAllGlobals();
    const { repo: setup, store } = await repository();
    const first = new BrowserDocumentStore();
    const second = new BrowserDocumentStore();
    repositories.push(first, second);
    vi.spyOn(first, 'stores').mockResolvedValue({ durable: store, memory: store });
    vi.spyOn(second, 'stores').mockResolvedValue({ durable: store, memory: store });

    let allowed = true;
    const denied = pickedFile('denied-restore.pdf', 'base bytes');
    Object.assign(denied.handle, {
        queryPermission: async () => (allowed ? 'granted' : 'prompt'),
        requestPermission: async () => (allowed ? 'granted' : 'denied'),
        getFile: async () => {
            if (!allowed) {
                throw new DOMException('Open the file again to restore read permission.', 'NotAllowedError');
            }
            return denied.file();
        },
    });
    const deniedSource = await setup.registerFile(denied.file(), { saveHandle: denied.handle });
    const deniedWorking = await setup.cloneAsWorkingCopy(deniedSource);
    const setupEntry = await setup.requireEntry(deniedWorking);
    expect(await setupEntry.doc!.setDrafts(null, { note: 'initial' })).toMatchObject({ status: 'stored' });
    await setup.release(deniedWorking);
    await setup.release(deniedSource);

    allowed = false;
    await expect(first.requireEntry(deniedWorking)).rejects.toMatchObject({ name: 'NotAllowedError' });
    expect(first.openEntries()).toEqual([]);

    const lockName = browserDocumentLockName(browserDocumentRefId(deniedWorking));
    const freeLock = await holdBrowserLock(lockName, 0);
    expect(freeLock).not.toBeNull();
    freeLock?.();

    allowed = true;
    const owner = await second.requireEntry(deniedWorking);
    expect(await holdBrowserLock(lockName, 0)).toBeNull();
    expect(await owner.doc!.setDrafts(null, { note: 'owner draft' })).toMatchObject({ status: 'stored' });

    let retryWrote = false;
    const retry = first.requireEntry(deniedWorking).then(async (entry) => {
        const beforeWrite = entry.doc!.state().drafts;
        const result = await entry.doc!.setDrafts(null, { note: 'after release' });
        retryWrote = true;
        return { beforeWrite, result };
    });
    await new Promise((resolve) => setTimeout(resolve, 25));
    expect(retryWrote).toBe(false);
    expect(owner.doc!.state().drafts).toEqual({ note: 'owner draft' });

    await second.release(deniedWorking);
    await expect(retry).resolves.toMatchObject({ beforeWrite: { note: 'owner draft' }, result: { status: 'stored' } });
});

it('releases a memory-only source and its stored bytes on last close while keeping shared, opening, durable and adopted sources alive', async () => {
    const localStorage = new MemoryStorage();
    vi.stubGlobal('window', { localStorage });
    const repo = new BrowserDocumentStore();
    repositories.push(repo);
    const memory = { port: createMemoryStorePort(), publication: browserPublication };
    vi.spyOn(repo, 'stores').mockResolvedValue({ durable: null, memory });

    // Repeated register/open/unload/close cycles leave neither entries nor memory-port directories behind.
    for (let index = 1; index <= 4; index += 1) {
        const source = await repo.registerFile(new File([encode(`doc-${index}`)], `drop-${index}.pdf`, { type: 'application/pdf' }));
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
    const shared = await repo.registerFile(new File([encode('shared-base')], 'shared.pdf', { type: 'application/pdf' }));
    const first = await repo.cloneAsWorkingCopy(shared);
    const second = await repo.cloneAsWorkingCopy(shared);
    repo.unload(shared);

    await expect(repo.cleanupDetachedDocument(first)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(shared)).resolves.toBe(false);
    expect(decode(await repo.read(shared))).toBe('shared-base');
    expect(decode(await repo.read(second))).toBe('shared-base');

    // The remaining working copy stays editable and saveable.
    const secondEntry = await repo.requireEntry(second);
    await repo.write(second, encode('shared-edited'), { expectedDocumentRevisionToken: repo.tokenOf(secondEntry) });
    const saved = pickedFile('saved.pdf', '');
    rememberFileHandle('shared-save', saved.handle);
    expect(await repo.save(second, repo.tokenOf(secondEntry), { saveAs: 'handle:shared-save' })).toMatchObject({ status: 'saved' });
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
    const failSource = await repo.registerFile(new File([encode('fail-open-base')], 'fail-open.pdf', { type: 'application/pdf' }));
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
    const retrySource = await repo.registerFile(new File([encode('retry-base')], 'retry.pdf', { type: 'application/pdf' }));
    const retryWorking = await repo.cloneAsWorkingCopy(retrySource);
    const retryEntered = gate();
    const retryRelease = gate();
    const passwordOpen = repo.withPendingOpen(
        [retrySource],
        async () => {
            retryEntered.resolve();
            await retryRelease.promise;
            return { kind: 'pdf-needs-password' as const };
        },
        (result) => result?.kind === 'pdf-needs-password',
    );
    await retryEntered.promise;
    await expect(repo.cleanupDetachedDocument(retryWorking)).resolves.toBe(true);
    await expect(repo.cleanupDetachedDocument(retrySource)).resolves.toBe(false);
    retryRelease.resolve();
    await expect(passwordOpen).resolves.toEqual({ kind: 'pdf-needs-password' });
    expect(decode(await repo.read(retrySource))).toBe('retry-base');
    await expect(repo.cleanupDetachedDocument(retrySource)).resolves.toBe(true);
    expect(await memory.port.list('documents')).toEqual([]);

    // Save As / handle adoption clears memoryOnly so closing the working copy keeps the durable handle-backed source.
    const adopted = await repo.registerFile(new File([encode('adopt-me')], 'adopt.pdf', { type: 'application/pdf' }));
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
    const { repo: durableRepo, store: durableStore } = await repository();
    vi.spyOn(durableRepo, 'stores').mockResolvedValue({
        durable: durableStore,
        memory: { port: createMemoryStorePort(), publication: browserPublication },
    });
    const durableSource = await durableRepo.registerFile(new File([encode('durable-doc')], 'durable.pdf', { type: 'application/pdf' }));
    const durableWorking = await durableRepo.cloneAsWorkingCopy(durableSource);
    await expect(durableRepo.cleanupDetachedDocument(durableWorking)).resolves.toBe(true);
    await expect(durableRepo.cleanupDetachedDocument(durableSource)).resolves.toBe(false);
    expect(decode(await durableRepo.read(durableSource))).toBe('durable-doc');
});

it('rejects a truncated stored revision snapshot in readableBlob with NotReadableError instead of returning a short Blob', async () => {
    const { repo, store } = await repository();
    const { ref } = await workingDocument(repo, '%PDF-1.7\ncomplete body\n%%EOF\n');
    vi.spyOn(store.port, 'read').mockResolvedValueOnce(encode('%PDF'));

    await expect(repo.readableBlob(ref)).rejects.toMatchObject({ name: 'NotReadableError' });
});

it('binds a content baseline lazily and refuses ordinary Save on same-size, same-mtime edits while keeping both versions', async () => {
    const { repo, store } = await repository();

    // Opening a picked file binds the File snapshot with metadata immediately without reading or hashing bytes.
    const fresh = pickedFile('fresh.pdf', '1234');
    const freshSource = await repo.registerFile(fresh.file(), { saveHandle: fresh.handle });
    const getFileSpy = vi.spyOn(fresh.handle, 'getFile');
    const witnessStartSpy = vi.spyOn(browserStorePort.browserWitnessPort, 'start');
    const freshWorking = await repo.cloneAsWorkingCopy(freshSource);
    const freshEntry = await repo.requireEntry(freshWorking);
    expect(getFileSpy).toHaveBeenCalledOnce();
    expect(witnessStartSpy).not.toHaveBeenCalled();
    expect(freshEntry.doc!.state().baseline).toBe(fileFact(fresh.file()));

    // First writer (stageAppend) prepares the content-v2 baseline before accepting edits.
    const freshEdit = await stageText(repo, freshWorking, repo.tokenOf(freshEntry), '9');
    expect(freshEntry.doc!.state().baseline).toContain('content-v2:');

    // Ordinary first Save: another program replaces the file with equal size and identical mtime after staging an edit.
    const freshMtime = fresh.disk.lastModified;
    fresh.disk.bytes = encode('5678');
    fresh.disk.lastModified = freshMtime;
    expect(await repo.save(freshWorking, repo.tokenOf(freshEntry), { commit: freshEdit })).toEqual({ status: 'conflict' });
    expect(decode(fresh.disk.bytes)).toBe('5678');
    expect(decode(await repo.read(freshWorking))).toBe('12349');

    // User keeps both versions via Save As to a separate handle.
    const savedCopy = pickedFile('fresh-copy.pdf', '');
    rememberFileHandle('fresh-copy', savedCopy.handle);
    expect(await repo.save(freshWorking, repo.tokenOf(freshEntry), { saveAs: 'handle:fresh-copy' })).toMatchObject({ status: 'saved' });
    expect(decode(savedCopy.disk.bytes)).toBe('12349');
    expect(decode(fresh.disk.bytes)).toBe('5678');

    // Same-size/same-mtime external replacement before first stageAppend must also conflict without materializing foreign bytes.
    const preEdit = pickedFile('pre-edit.pdf', '1234');
    const preEditWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(preEdit.file(), { saveHandle: preEdit.handle }));
    const preEditEntry = await repo.requireEntry(preEditWorking);
    preEdit.disk.bytes = encode('5678');
    await expect(stageText(repo, preEditWorking, repo.tokenOf(preEditEntry), '9')).rejects.toThrow();
    expect(preEditEntry.doc!.state().current).toBeNull();

    // Repeat Save flow: normal saves succeed (running only one content pass over the old file) and same-size/same-mtime replacement still conflicts.
    const picked = pickedFile('picked.pdf', 'AAAA');
    const working = await repo.cloneAsWorkingCopy(await repo.registerFile(picked.file(), { saveHandle: picked.handle }));
    const entry = await repo.requireEntry(working);

    const edit1 = await stageText(repo, working, repo.tokenOf(entry), '1111');
    const witnessCallsOnSave = vi.spyOn(browserStorePort, 'blobContentWitness');
    expect(await repo.save(working, repo.tokenOf(entry), { commit: edit1 })).toMatchObject({ status: 'saved' });
    // Exactly 1 content pass over the old file before close + 1 read-back witness after close = 2 total (not 3).
    expect(witnessCallsOnSave).toHaveBeenCalledTimes(2);
    witnessCallsOnSave.mockRestore();
    expect(decode(picked.disk.bytes)).toBe('AAAA1111');
    expect(entry.doc!.state().baseline).toContain('content-v2:');

    const edit2 = await stageText(repo, working, repo.tokenOf(entry), '2222');
    expect(await repo.save(working, repo.tokenOf(entry), { commit: edit2 })).toMatchObject({ status: 'saved' });
    expect(decode(picked.disk.bytes)).toBe('AAAA11112222');

    const savedMtime = picked.disk.lastModified;
    picked.disk.bytes = encode('BBBBXXXXXXXX');
    expect(picked.disk.bytes.byteLength).toBe(encode('AAAA11112222').byteLength);
    picked.disk.lastModified = savedMtime;

    const edit3 = await stageText(repo, working, repo.tokenOf(entry), '3333');
    expect(await repo.save(working, repo.tokenOf(entry), { commit: edit3 })).toEqual({ status: 'conflict' });
    expect(decode(picked.disk.bytes)).toBe('BBBBXXXXXXXX');

    // Another program replaces the file with the same size and mtime while the new bytes are being written: it wins too.
    const slow = pickedFile('slow.pdf', '1234');
    const slowWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(slow.file(), { saveHandle: slow.handle }));
    const slowEntry = await repo.requireEntry(slowWorking);
    const slowEdit = await stageText(repo, slowWorking, repo.tokenOf(slowEntry), '9');
    const openWritable = slow.handle.createWritable.bind(slow.handle);
    vi.spyOn(slow.handle, 'createWritable').mockImplementation(async () => {
        const writable = await openWritable();
        slow.disk.bytes = encode('5678');
        return writable;
    });
    expect(await repo.save(slowWorking, repo.tokenOf(slowEntry), { commit: slowEdit })).toEqual({ status: 'conflict' });
    expect(decode(slow.disk.bytes)).toBe('5678');

    // Legacy metadata-only manifest recovered from disk without content-v2 refuses ordinary Save before createWritable.
    const legacy = pickedFile('legacy.pdf', '1234');
    const legacySource = await repo.registerFile(legacy.file(), { saveHandle: legacy.handle });
    const legacyWorking = await repo.cloneAsWorkingCopy(legacySource);
    const legacyEntry = await repo.requireEntry(legacyWorking);
    const legacyEdit = await stageText(repo, legacyWorking, repo.tokenOf(legacyEntry), '9');
    const legacyId = legacyEntry.doc!.id;
    const manifestPath = `documents/${legacyId}/manifest.json`;
    const manifestJson = JSON.parse(decode(await store.port.read(manifestPath))) as Record<string, unknown>;
    manifestJson.baseline = fileFact(legacy.file());
    await store.port.writeAtomic(manifestPath, encode(JSON.stringify(manifestJson)));
    const reopenedLegacyDoc = await openDocument(store, legacyId);
    expect(reopenedLegacyDoc.state().baseline).not.toContain('content-v2:');
    legacy.disk.bytes = encode('5678');
    const legacyWritable = vi.spyOn(legacy.handle, 'createWritable');
    expect(await reopenedLegacyDoc.save({ expected: 1, commit: { kind: 'rewrite', source: new Blob(['12349']), drafts: 'keep' } })).toEqual(
        {
            status: 'conflict',
        },
    );
    expect(legacyWritable).not.toHaveBeenCalled();
    expect(decode(legacy.disk.bytes)).toBe('5678');
    await reopenedLegacyDoc.close();
    void legacyEdit;

    // Download fallback behaves as today.
    const anchor = { click: vi.fn(), remove: vi.fn(), style: {}, download: '', rel: '', href: '' };
    vi.stubGlobal('document', { createElement: () => anchor, body: { append: vi.fn() } });
    vi.stubGlobal('window', { setTimeout: vi.fn() });
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:download-check');
    const dl = await workingDocument(repo, 'dl-base');
    const dlEdit = await stageText(repo, dl.ref, repo.tokenOf(dl.entry), '-next');
    expect(await repo.save(dl.ref, repo.tokenOf(dl.entry), { commit: dlEdit, saveAs: 'download:dl.pdf' })).toMatchObject({
        status: 'saved',
    });
    expect(anchor.click).toHaveBeenCalledOnce();
});

it('resolves opening while the deferred baseline hash is held back, cancels it on close, and waits then detects same-size same-mtime overwrite on Save', async () => {
    const { repo } = await repository();

    // 1. Opening resolves immediately while the deferred hash is held back, and closing cancels the running hash.
    const gated = pickedFile('deferred-open.pdf', 'OPEN-1234');
    const releaseCloseHash = Promise.withResolvers<void>();
    const cancelSpy = vi.fn();
    const realStart = browserStorePort.browserWitnessPort.start.bind(browserStorePort.browserWitnessPort);
    const startSpy = vi.spyOn(browserStorePort.browserWitnessPort, 'start').mockImplementation((blob, options) => {
        const inner = realStart(blob, options);
        return {
            promise: releaseCloseHash.promise.then(() => inner.promise),
            promote: vi.fn(() => inner.promote()),
            cancel: () => {
                cancelSpy();
                inner.cancel();
            },
        };
    });

    const source = await repo.registerFile(gated.file(), { saveHandle: gated.handle });
    const working = await repo.cloneAsWorkingCopy(source);
    const entry = await repo.requireEntry(working);
    expect(entry.doc!.state().baseline).toBe(fileFact(gated.file()));
    expect(startSpy).not.toHaveBeenCalled();

    // Background hashing begins only after the first page is shown.
    repo.notifyFirstPageRendered([working]);
    expect(startSpy).toHaveBeenCalledOnce();
    expect(startSpy).toHaveBeenCalledWith(entry.file, { background: true });
    // Closing the document drops and cancels the running hash immediately.
    await repo.release(working);
    expect(cancelSpy).toHaveBeenCalledOnce();
    releaseCloseHash.resolve();

    // 2. A Save during the running hash waits, promotes the single hash, reports wait status,
    //    and detects a same-size, same-mtime overwrite instead of overwriting it.
    startSpy.mockReset();
    const saveGate = Promise.withResolvers<void>();
    const promoteSpy = vi.fn();
    startSpy.mockImplementation((blob, options) => {
        const inner = realStart(blob, options);
        return {
            promise: saveGate.promise.then(() => inner.promise),
            promote: () => {
                promoteSpy();
                inner.promote();
            },
            cancel: () => inner.cancel(),
        };
    });

    const race = pickedFile('race.pdf', 'AAAA-1111');
    const raceSource = await repo.registerFile(race.file(), { saveHandle: race.handle });
    const raceWorking = await repo.cloneAsWorkingCopy(raceSource);
    const raceEntry = await repo.requireEntry(raceWorking);
    // Write user edits directly (rewrite does not require baseline yet), then trigger first-page background hash.
    await repo.write(raceWorking, encode('USER-EDITED-9999'), { expectedDocumentRevisionToken: repo.tokenOf(raceEntry) });
    repo.notifyFirstPageRendered([raceWorking]);
    expect(startSpy).toHaveBeenCalledOnce();

    // While the opening snapshot's hash is still running, another program overwrites the file with the same size & mtime.
    const sameMtime = race.disk.lastModified;
    race.disk.bytes = encode('BBBB-2222');
    expect(race.disk.bytes.byteLength).toBe(encode('AAAA-1111').byteLength);
    race.disk.lastModified = sameMtime;

    const waitEvents: boolean[] = [];
    const stopWait = repo.onDocumentBaselineCheckWaitChanged((event) => {
        if (event.documentRef === raceWorking) {
            waitEvents.push(event.waiting);
        }
    });
    let settled = false;
    const savePromise = repo.save(raceWorking, repo.tokenOf(raceEntry)).then((result) => {
        settled = true;
        return result;
    });
    await expect.poll(() => promoteSpy.mock.calls.length).toBe(1);
    expect(settled).toBe(false);
    expect(waitEvents).toEqual([true]);

    saveGate.resolve();
    expect(await savePromise).toEqual({ status: 'conflict' });
    stopWait();
    expect(waitEvents).toEqual([true, false]);
    expect(startSpy).toHaveBeenCalledOnce();
    expect(decode(race.disk.bytes)).toBe('BBBB-2222');
    expect(decode(await repo.read(raceWorking))).toBe('USER-EDITED-9999');

    // 3. Metadata change while hashing refuses Save with conflict (never silent overwrite).
    startSpy.mockReset();
    const metaChangeGate = Promise.withResolvers<void>();
    startSpy.mockImplementation((blob, options) => {
        const inner = realStart(blob, options);
        return {
            promise: metaChangeGate.promise.then(() => inner.promise),
            promote: () => inner.promote(),
            cancel: () => inner.cancel(),
        };
    });
    const metaChanged = pickedFile('meta-changed-hash.pdf', '1234');
    const metaChangedWorking = await repo.cloneAsWorkingCopy(
        await repo.registerFile(metaChanged.file(), { saveHandle: metaChanged.handle }),
    );
    const metaChangedEntry = await repo.requireEntry(metaChangedWorking);
    await repo.write(metaChangedWorking, encode('9999'), { expectedDocumentRevisionToken: repo.tokenOf(metaChangedEntry) });
    const metaSavePromise = repo.save(metaChangedWorking, repo.tokenOf(metaChangedEntry));
    metaChanged.disk.bytes = encode('5678-longer');
    metaChanged.disk.lastModified += 5;
    metaChangeGate.resolve();
    expect(await metaSavePromise).toEqual({ status: 'conflict' });
    expect(decode(metaChanged.disk.bytes)).toBe('5678-longer');
});

it('stages manifest before the final destination check and catches both mtime and same-metadata writes landing during a delayed manifest commit', async () => {
    const { repo, store } = await repository();

    // Case 1: Another program writes newer bytes (with updated mtime) while manifest staging is delayed.
    const delayedMtime = pickedFile('delayed-stage-mtime.pdf', '1234');
    const delayedMtimeWorking = await repo.cloneAsWorkingCopy(
        await repo.registerFile(delayedMtime.file(), { saveHandle: delayedMtime.handle }),
    );
    const delayedMtimeEntry = await repo.requireEntry(delayedMtimeWorking);
    const delayedMtimeEdit = await stageText(repo, delayedMtimeWorking, repo.tokenOf(delayedMtimeEntry), '9');
    const originalWriteAtomic = store.port.writeAtomic.bind(store.port);
    let injectedMtimeRace = false;
    vi.spyOn(store.port, 'writeAtomic').mockImplementation(async (path, bytes) => {
        if (!injectedMtimeRace && path.endsWith('/manifest.json') && decode(bytes).includes('"pendingPublish"')) {
            injectedMtimeRace = true;
            // External write lands while manifest staging is in flight.
            delayedMtime.disk.bytes = encode('EXTERNAL-NEWER');
            delayedMtime.disk.lastModified += 10;
        }
        return originalWriteAtomic(path, bytes);
    });
    expect(await repo.save(delayedMtimeWorking, repo.tokenOf(delayedMtimeEntry), { commit: delayedMtimeEdit })).toEqual({
        status: 'conflict',
    });
    expect(injectedMtimeRace).toBe(true);
    expect(decode(delayedMtime.disk.bytes)).toBe('EXTERNAL-NEWER');
    expect(delayedMtimeEntry.doc!.snapshot().pendingPublish).toBeUndefined();

    // Case 2: Another program replaces the destination with same size and identical mtime while manifest staging is delayed.
    const delayedSameMeta = pickedFile('delayed-stage-same-meta.pdf', 'AAAA');
    const delayedSameMetaWorking = await repo.cloneAsWorkingCopy(
        await repo.registerFile(delayedSameMeta.file(), { saveHandle: delayedSameMeta.handle }),
    );
    const delayedSameMetaEntry = await repo.requireEntry(delayedSameMetaWorking);
    const delayedSameMetaEdit = await stageText(repo, delayedSameMetaWorking, repo.tokenOf(delayedSameMetaEntry), '1');
    let injectedSameMetaRace = false;
    vi.spyOn(store.port, 'writeAtomic').mockImplementation(async (path, bytes) => {
        if (!injectedSameMetaRace && path.endsWith('/manifest.json') && decode(bytes).includes('"pendingPublish"')) {
            injectedSameMetaRace = true;
            const sameMtime = delayedSameMeta.disk.lastModified;
            delayedSameMeta.disk.bytes = encode('BBBB');
            delayedSameMeta.disk.lastModified = sameMtime;
        }
        return originalWriteAtomic(path, bytes);
    });
    expect(await repo.save(delayedSameMetaWorking, repo.tokenOf(delayedSameMetaEntry), { commit: delayedSameMetaEdit })).toEqual({
        status: 'conflict',
    });
    expect(injectedSameMetaRace).toBe(true);
    expect(decode(delayedSameMeta.disk.bytes)).toBe('BBBB');
    expect(delayedSameMetaEntry.doc!.snapshot().pendingPublish).toBeUndefined();

    // Case 3: Another program writes a newer file while the final content hash runs -> fresh getFile() right before close catches it.
    const duringFinalHash = pickedFile('during-final-hash.pdf', '1234');
    const duringFinalHashWorking = await repo.cloneAsWorkingCopy(
        await repo.registerFile(duringFinalHash.file(), { saveHandle: duringFinalHash.handle }),
    );
    const duringFinalHashEntry = await repo.requireEntry(duringFinalHashWorking);
    const duringFinalHashEdit = await stageText(repo, duringFinalHashWorking, repo.tokenOf(duringFinalHashEntry), '9');
    vi.spyOn(store.port, 'writeAtomic').mockImplementation(originalWriteAtomic);
    const realBlobWitness = browserStorePort.blobContentWitness;
    let injectedDuringFinalHash = false;
    const finalHashSpy = vi.spyOn(browserStorePort, 'blobContentWitness').mockImplementation(async (blob, options) => {
        const result = await realBlobWitness(blob, options);
        if (!injectedDuringFinalHash) {
            injectedDuringFinalHash = true;
            // External edit lands while the final snapshot hash finishes, before writable.close().
            duringFinalHash.disk.bytes = encode('ARRIVED-DURING-HASH');
            duringFinalHash.disk.lastModified += 10;
        }
        return result;
    });
    expect(await repo.save(duringFinalHashWorking, repo.tokenOf(duringFinalHashEntry), { commit: duringFinalHashEdit })).toEqual({
        status: 'conflict',
    });
    finalHashSpy.mockRestore();
    expect(injectedDuringFinalHash).toBe(true);
    expect(decode(duringFinalHash.disk.bytes)).toBe('ARRIVED-DURING-HASH');
    expect(duringFinalHashEntry.doc!.snapshot().pendingPublish).toBeUndefined();
});

it('keeps the opened-bytes content proof across a failed atomic manifest commit, reuses it on retry, and catches a same-metadata substitution between attempts', async () => {
    const { repo, store } = await repository();
    const originalWriteAtomic = store.port.writeAtomic.bind(store.port);

    // 1. Failed atomic manifest commit during first revision creation -> retry succeeds reusing proof without re-hashing.
    const retryDoc = pickedFile('commit-retry.pdf', 'OPEN-1234');
    const retrySource = await repo.registerFile(retryDoc.file(), { saveHandle: retryDoc.handle });
    const retryWorking = await repo.cloneAsWorkingCopy(retrySource);
    const retryEntry = await repo.requireEntry(retryWorking);
    const retryManifestPath = `documents/${retryEntry.doc!.id}/manifest.json`;
    const startSpy = vi.spyOn(browserStorePort.browserWitnessPort, 'start');
    let failOnce = true;
    const writeAtomicSpy = vi.spyOn(store.port, 'writeAtomic').mockImplementation(async (path, bytes) => {
        if (failOnce && path === retryManifestPath) {
            failOnce = false;
            throw new DOMException('Disk full during atomic manifest commit', 'QuotaExceededError');
        }
        return originalWriteAtomic(path, bytes);
    });

    await expect(stageText(repo, retryWorking, repo.tokenOf(retryEntry), '-edit')).rejects.toMatchObject({ name: 'QuotaExceededError' });
    expect(startSpy).toHaveBeenCalledOnce();
    // Manifest still holds only metadata; proof was NOT retired before commit succeeded.
    expect(retryEntry.doc!.state().baseline).toBe(fileFact(retryDoc.file()));
    expect(retryEntry.doc!.state().current).toBeNull();
    expect(retryEntry.deferredBaseline).toBeDefined();

    // Retry after disk space returns: reuses the settled proof without re-hashing, commits content-v2, and Save succeeds.
    const lease = await stageText(repo, retryWorking, repo.tokenOf(retryEntry), '-edit');
    expect(startSpy).toHaveBeenCalledOnce();
    expect(retryEntry.doc!.state().baseline).toContain('content-v2:');
    expect(retryEntry.deferredBaseline).toBeUndefined();
    expect(await repo.save(retryWorking, repo.tokenOf(retryEntry), { commit: lease })).toMatchObject({ status: 'saved' });
    expect(decode(retryDoc.disk.bytes)).toBe('OPEN-1234-edit');

    // 2. Failed atomic manifest commit followed by a same-size, same-mtime substitution between attempts -> retry detects conflict.
    const swapDoc = pickedFile('commit-swap.pdf', 'AAAA-1111');
    const swapSource = await repo.registerFile(swapDoc.file(), { saveHandle: swapDoc.handle });
    const swapWorking = await repo.cloneAsWorkingCopy(swapSource);
    const swapEntry = await repo.requireEntry(swapWorking);
    const swapManifestPath = `documents/${swapEntry.doc!.id}/manifest.json`;
    startSpy.mockClear();
    let failSwapOnce = true;
    writeAtomicSpy.mockImplementation(async (path, bytes) => {
        if (failSwapOnce && path === swapManifestPath) {
            failSwapOnce = false;
            throw new DOMException('Disk full during atomic manifest commit', 'QuotaExceededError');
        }
        return originalWriteAtomic(path, bytes);
    });

    await expect(stageText(repo, swapWorking, repo.tokenOf(swapEntry), '-edit')).rejects.toMatchObject({ name: 'QuotaExceededError' });
    expect(startSpy).toHaveBeenCalledOnce();
    expect(swapEntry.doc!.state().baseline).toBe(fileFact(swapDoc.file()));
    expect(swapEntry.doc!.state().current).toBeNull();

    // Same-size, same-mtime external substitution lands between the failed commit and retry.
    const sameMtime = swapDoc.disk.lastModified;
    swapDoc.disk.bytes = encode('BBBB-2222');
    expect(swapDoc.disk.bytes.byteLength).toBe(encode('AAAA-1111').byteLength);
    swapDoc.disk.lastModified = sameMtime;

    await expect(stageText(repo, swapWorking, repo.tokenOf(swapEntry), '-edit')).rejects.toBeInstanceOf(BrowserDocumentSourceChangedError);
    expect(startSpy).toHaveBeenCalledOnce();
    expect(swapEntry.doc!.state().current).toBeNull();
    expect(decode(swapDoc.disk.bytes)).toBe('BBBB-2222');

    // 3. Rewrite + failed enrichment commit on Save + same-metadata swap between attempts -> Save retry returns conflict.
    const saveSwap = pickedFile('save-commit-swap.pdf', 'CCCC-3333');
    const saveSwapWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(saveSwap.file(), { saveHandle: saveSwap.handle }));
    const saveSwapEntry = await repo.requireEntry(saveSwapWorking);
    writeAtomicSpy.mockImplementation(originalWriteAtomic);
    await repo.write(saveSwapWorking, encode('USER-EDITED'), { expectedDocumentRevisionToken: repo.tokenOf(saveSwapEntry) });
    const saveSwapManifestPath = `documents/${saveSwapEntry.doc!.id}/manifest.json`;
    startSpy.mockClear();
    let failSaveEnrichOnce = true;
    writeAtomicSpy.mockImplementation(async (path, bytes) => {
        if (failSaveEnrichOnce && path === saveSwapManifestPath) {
            failSaveEnrichOnce = false;
            throw new DOMException('Disk full during baseline enrichment commit', 'QuotaExceededError');
        }
        return originalWriteAtomic(path, bytes);
    });
    await expect(repo.save(saveSwapWorking, repo.tokenOf(saveSwapEntry))).rejects.toMatchObject({ name: 'QuotaExceededError' });
    expect(startSpy).toHaveBeenCalledOnce();
    expect(saveSwapEntry.doc!.state().baseline).toBe(fileFact(saveSwap.file()));

    const saveSwapMtime = saveSwap.disk.lastModified;
    saveSwap.disk.bytes = encode('DDDD-4444');
    saveSwap.disk.lastModified = saveSwapMtime;
    expect(await repo.save(saveSwapWorking, repo.tokenOf(saveSwapEntry))).toEqual({ status: 'conflict' });
    expect(startSpy).toHaveBeenCalledOnce();
    expect(decode(saveSwap.disk.bytes)).toBe('DDDD-4444');
});

it('cancels hung verification immediately on close, expires on timeout, ignores late answers, and keeps transient access failures retryable', async () => {
    const { repo } = await repository();
    const { repo: expiringRepo } = await repository({ baselineVerificationTimeoutMs: 30 });
    const realStart = browserStorePort.browserWitnessPort.start.bind(browserStorePort.browserWitnessPort);

    // 1. Hung Blob read: closing cancels immediately without waiting for the hung promise, and late replies are ignored.
    const hungBlob = pickedFile('hung-blob.pdf', 'HUNG-1111');
    const lateBlobAnswer = Promise.withResolvers<string>();
    const startSpy = vi.spyOn(browserStorePort.browserWitnessPort, 'start').mockImplementation(() => ({
        promise: lateBlobAnswer.promise,
        promote: vi.fn(),
        cancel: vi.fn(),
    }));
    const hungBlobWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(hungBlob.file(), { saveHandle: hungBlob.handle }));
    const hungBlobEntry = await repo.requireEntry(hungBlobWorking);
    await repo.write(hungBlobWorking, encode('EDITED-1111'), { expectedDocumentRevisionToken: repo.tokenOf(hungBlobEntry) });

    const hungBlobSave = repo.save(hungBlobWorking, repo.tokenOf(hungBlobEntry));
    void hungBlobSave.catch(() => undefined);
    await expect.poll(() => startSpy.mock.calls.length).toBe(1);
    // `lateBlobAnswer` is still unresolved; `release` must settle without waiting for it.
    await repo.release(hungBlobWorking);
    await expect(hungBlobSave).rejects.toMatchObject({ code: 'STALE_REVISION' });
    lateBlobAnswer.resolve('content-v2:9:deadbeef');
    await Promise.resolve();
    expect(decode(hungBlob.disk.bytes)).toBe('HUNG-1111');

    // 2. Hung handle.getFile() after hash completes: closing cancels immediately and late handle replies are ignored.
    startSpy.mockImplementation((blob, options) => realStart(blob, options));
    const hungHandle = pickedFile('hung-handle.pdf', 'HUNG-2222');
    const hungHandleWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(hungHandle.file(), { saveHandle: hungHandle.handle }));
    const hungHandleEntry = await repo.requireEntry(hungHandleWorking);
    await repo.write(hungHandleWorking, encode('EDITED-2222'), { expectedDocumentRevisionToken: repo.tokenOf(hungHandleEntry) });

    const lateHandleFile = Promise.withResolvers<File>();
    const getFileSpy = vi.spyOn(hungHandle.handle, 'getFile').mockImplementation(() => lateHandleFile.promise);
    const hungHandleSave = repo.save(hungHandleWorking, repo.tokenOf(hungHandleEntry));
    void hungHandleSave.catch(() => undefined);
    await expect.poll(() => getFileSpy.mock.calls.length).toBe(1);
    // `lateHandleFile` is still unresolved; `release` must settle without waiting for it.
    await repo.release(hungHandleWorking);
    await expect(hungHandleSave).rejects.toMatchObject({ code: 'STALE_REVISION' });
    lateHandleFile.resolve(hungHandle.file());
    await Promise.resolve();
    expect(decode(hungHandle.disk.bytes)).toBe('HUNG-2222');

    // 3. Expiring verification times out cleanly without writing, ignores late answers, and retries cleanly once responsive.
    const slowHandle = pickedFile('timeout-handle.pdf', 'TIME-3333');
    const slowHandleWorking = await expiringRepo.cloneAsWorkingCopy(
        await expiringRepo.registerFile(slowHandle.file(), { saveHandle: slowHandle.handle }),
    );
    const slowHandleEntry = await expiringRepo.requireEntry(slowHandleWorking);
    await expiringRepo.write(slowHandleWorking, encode('EDITED-3333'), {
        expectedDocumentRevisionToken: expiringRepo.tokenOf(slowHandleEntry),
    });

    const neverFile = Promise.withResolvers<File>();
    const slowGetFileSpy = vi.spyOn(slowHandle.handle, 'getFile').mockImplementationOnce(() => neverFile.promise);
    startSpy.mockClear();
    await expect(expiringRepo.save(slowHandleWorking, expiringRepo.tokenOf(slowHandleEntry))).rejects.toMatchObject({
        name: 'TimeoutError',
    });
    expect(decode(slowHandle.disk.bytes)).toBe('TIME-3333');
    expect(startSpy).toHaveBeenCalledOnce();
    // Late answer from the timed-out getFile() is ignored, and proof from the completed hash is retained for retry.
    neverFile.resolve(slowHandle.file());
    await Promise.resolve();
    slowGetFileSpy.mockRestore();
    expect(await expiringRepo.save(slowHandleWorking, expiringRepo.tokenOf(slowHandleEntry))).toMatchObject({ status: 'saved' });
    expect(startSpy).toHaveBeenCalledOnce();
    expect(decode(slowHandle.disk.bytes)).toBe('EDITED-3333');

    // 4. Transient access failures (NotReadableError on Blob read, NotAllowedError on handle.getFile()) are retryable,
    //    NOT cached forever and NOT coerced into conflict; original File and proof stay valid and still catch swaps.
    const transient = pickedFile('transient-access.pdf', 'TRAN-4444');
    const transientWorking = await repo.cloneAsWorkingCopy(await repo.registerFile(transient.file(), { saveHandle: transient.handle }));
    const transientEntry = await repo.requireEntry(transientWorking);
    await repo.write(transientWorking, encode('EDITED-4444'), { expectedDocumentRevisionToken: repo.tokenOf(transientEntry) });

    startSpy.mockImplementationOnce(() => ({
        promise: Promise.reject(new DOMException('Cloud drive temporarily disconnected', 'NotReadableError')),
        promote: vi.fn(),
        cancel: vi.fn(),
    }));
    await expect(repo.save(transientWorking, repo.tokenOf(transientEntry))).rejects.toMatchObject({ name: 'NotReadableError' });
    expect(decode(transient.disk.bytes)).toBe('TRAN-4444');

    // Next attempt hashes successfully, then handle.getFile() transiently throws NotAllowedError: proof is kept and retryable.
    vi.spyOn(transient.handle, 'getFile').mockRejectedValueOnce(new DOMException('Permission temporarily suspended', 'NotAllowedError'));
    await expect(repo.save(transientWorking, repo.tokenOf(transientEntry))).rejects.toMatchObject({ name: 'NotAllowedError' });
    expect(decode(transient.disk.bytes)).toBe('TRAN-4444');

    // Once rights return, retry reuses the retained proof and STILL catches a same-size, same-mtime swap.
    const swapMtime = transient.disk.lastModified;
    transient.disk.bytes = encode('SWAPPED-4');
    expect(transient.disk.bytes.byteLength).toBe(encode('TRAN-4444').byteLength);
    transient.disk.lastModified = swapMtime;
    expect(await repo.save(transientWorking, repo.tokenOf(transientEntry))).toEqual({ status: 'conflict' });
    expect(decode(transient.disk.bytes)).toBe('SWAPPED-4');
});

it('keeps distinct same-name same-size durable imports in Recent and only merges proven equal content', async () => {
    const storage = new MemoryStorage();
    vi.stubGlobal('localStorage', storage);
    vi.stubGlobal('window', { localStorage: storage });
    vi.stubGlobal('indexedDB', new FakeIndexedDbFactory());

    const { repo, store } = await repository();
    vi.spyOn(repo, 'stores').mockResolvedValue({
        durable: store,
        memory: { port: createMemoryStorePort(), publication: browserPublication },
    });
    const first = new File([encode('AAAA-1111')], 'report.pdf', { type: 'application/pdf' });
    const different = new File([encode('BBBB-2222')], 'report.pdf', { type: 'application/pdf' });
    const identical = new File([encode('AAAA-1111')], 'report.pdf', { type: 'application/pdf' });
    expect(different.size).toBe(first.size);

    const refA = await repo.registerFile(first, { retention: 'durable' });
    await repo.touchRecentFile(refA);
    const refB = await repo.registerFile(different, { retention: 'durable' });
    await repo.touchRecentFile(refB);

    expect(repo.getRecentFiles().map((entry) => entry.originalPath)).toEqual([refB, refA]);
    expect(decode(await repo.read(refA))).toBe('AAAA-1111');
    expect(decode(await repo.read(refB))).toBe('BBBB-2222');

    // Re-importing identical bytes merges refA while keeping the distinct refB untouched.
    const refA2 = await repo.registerFile(identical, { retention: 'durable' });
    await repo.touchRecentFile(refA2);
    expect(repo.getRecentFiles().map((entry) => entry.originalPath)).toEqual([refA2, refB]);
    expect(decode(await repo.read(refB))).toBe('BBBB-2222');

    // Unknown stored candidates without cached contentIdentity are NOT hashed during touchRecentFile();
    // both entries stay until notifyFirstPageRendered() triggers deferred reconciliation.
    const rawRecent = JSON.parse(storage.getItem(BROWSER_RECENT_FILES_STORAGE_KEY)!) as
        Array<Record<string, unknown>> | { files: Array<Record<string, unknown>> };
    const recentItems = Array.isArray(rawRecent) ? rawRecent : rawRecent.files;
    for (const item of recentItems) {
        delete item.contentIdentity;
    }
    storage.setItem(BROWSER_RECENT_FILES_STORAGE_KEY, JSON.stringify(rawRecent));

    const witnessSpy = vi.spyOn(browserStorePort, 'blobContentWitness');
    const refA3 = await repo.registerFile(new File([encode('AAAA-1111')], 'report.pdf', { type: 'application/pdf' }), {
        retention: 'durable',
    });
    const refA3Working = await repo.cloneAsWorkingCopy(refA3);
    await repo.touchRecentFile(refA3);
    expect(witnessSpy).not.toHaveBeenCalled();
    expect(repo.getRecentFiles().map((entry) => entry.originalPath)).toEqual([refA3, refA2, refB]);

    // After the first page paints, deferred reconciliation proves refA3 === refA2 and merges them while keeping refB.
    repo.notifyFirstPageRendered([refA3Working, refA3]);
    await expect.poll(() => repo.getRecentFiles().map((entry) => entry.originalPath)).toEqual([refA3, refB]);

    // Deferred Recent candidate hashing uses background scheduling and cancels immediately if the document closes.
    const rawRecent2 = JSON.parse(storage.getItem(BROWSER_RECENT_FILES_STORAGE_KEY)!) as
        Array<Record<string, unknown>> | { files: Array<Record<string, unknown>> };
    const recentItems2 = Array.isArray(rawRecent2) ? rawRecent2 : rawRecent2.files;
    for (const item of recentItems2) {
        delete item.contentIdentity;
    }
    storage.setItem(BROWSER_RECENT_FILES_STORAGE_KEY, JSON.stringify(rawRecent2));

    const cancelRecentHash = vi.fn();
    const recentHashGate = Promise.withResolvers<string>();
    const recentStartSpy = vi.spyOn(browserStorePort.browserWitnessPort, 'start').mockImplementation(() => ({
        promise: recentHashGate.promise,
        promote: vi.fn(),
        cancel: cancelRecentHash,
    }));
    const refC = await repo.registerFile(new File([encode('AAAA-1111')], 'report.pdf', { type: 'application/pdf' }), {
        retention: 'durable',
    });
    const entryC = await repo.requireEntry(refC);
    // Clear stored baseline witness on refC to force candidate content hashing during deferred reconciliation.
    const docCManifestPath = `documents/${entryC.doc!.id}/manifest.json`;
    const docCManifest = JSON.parse(decode(await store.port.read(docCManifestPath))) as Record<string, unknown>;
    delete docCManifest.baseline;
    if (docCManifest.current && typeof docCManifest.current === 'object') {
        delete (docCManifest.current as Record<string, unknown>).witness;
    }
    await store.port.writeAtomic(docCManifestPath, encode(JSON.stringify(docCManifest)));
    await repo.release(refC);
    const refCHydrated = await repo.requireEntry(refC);
    await repo.touchRecentFile(refC);
    expect(recentStartSpy).not.toHaveBeenCalled();

    repo.notifyFirstPageRendered([refC]);
    await expect.poll(() => recentStartSpy.mock.calls.length).toBe(1);
    expect(recentStartSpy).toHaveBeenCalledWith(expect.any(Blob), { background: true });
    // Closing the document aborts the background Recent hash without merging unverified entries.
    await repo.release(refCHydrated.ref);
    expect(cancelRecentHash).toHaveBeenCalledOnce();
    expect(repo.getRecentFiles().map((entry) => entry.originalPath)).toEqual([refC, refA3, refB]);
});
