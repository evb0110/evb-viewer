import { createHash } from 'node:crypto';
import { promises } from 'node:fs';
import {
    chmod,
    cp,
    link,
    mkdir,
    mkdtemp,
    open as openFile,
    readFile,
    readdir,
    rename,
    rm,
    stat,
    symlink,
    truncate,
    writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { collectDocuments } from '@document-store/collectDocuments';
import { contentWitness } from '@document-store/contentWitness';
import {
    createDocument,
    DamagedDocumentError,
    type DocumentDirectory,
    forkDocument,
    type IDocumentStore,
    type IPublicationPort,
    openDocument,
    SavePublicationError,
    type TDocumentInit,
    type TDraftsAfter,
} from '@document-store/documentDirectory';
import { decodeManifest, type IManifest } from '@document-store/manifest';
import { copyNewFile, copyNewWorkingFile, createNodeStorePort } from '@document-store/nodeStorePort';
import type { IStoreFile, IStorePort } from '@document-store/storePort';
import {
    type IUnreadableEntry,
    readWorkspaceCheckpoints,
    removeWorkspaceCheckpoint,
    writeWorkspaceCheckpoint,
} from '@document-store/workspaceCheckpoint';

const encode = (text: string) => new TextEncoder().encode(text);
const append = (text: string, drafts: TDraftsAfter = 'clear') => ({ kind: 'append' as const, bytes: encode(text), drafts });
const rewrite = (text: string) => ({
    kind: 'rewrite' as const,
    source: (file: IStoreFile) => file.writeAt(0, encode(text)),
    drafts: 'clear' as const,
});
const witnessOf = (bytes: Uint8Array) =>
    contentWitness(bytes.byteLength, async (offset, length) => bytes.subarray(offset, offset + length));

let workDir = '';
let root = '';
const live: DocumentDirectory[] = [];
beforeEach(async () => {
    workDir = await mkdtemp(path.join(tmpdir(), 'document-store-'));
    root = path.join(workDir, 'store');
});
afterEach(async () => {
    await Promise.all(live.splice(0).map((doc) => doc.close()));
    await rm(workDir, { recursive: true, force: true });
});

/** Destinations are files in the work directory; `onPublished` runs after the bytes are written. */
function filePublication(onPublished = () => {}): IPublicationPort {
    const witness = async (destination: string) => {
        const content = await readFile(destination).catch(() => null);
        return content && witnessOf(content);
    };
    return {
        witness,
        source: async (destination) => destination,
        async publish(destination, source, expected, stage) {
            if (expected !== null && (await witness(destination)) !== expected) {
                return { status: 'conflict' };
            }
            const bytes = await source.file.readAt(0, source.length);
            const published = await witnessOf(bytes);
            await stage(published);
            await writeFile(destination, bytes);
            onPublished();
            return { status: 'published', witness: published };
        },
    };
}

const store = (port: IStorePort = createNodeStorePort(root), publication = filePublication()): IDocumentStore => ({ port, publication });
const keep = (doc: DocumentDirectory) => (live.push(doc), doc);
const create = async (into: IDocumentStore, init: TDocumentInit) => keep(await createDocument(into, init));
const open = async (from: IDocumentStore, id: string) => keep(await openDocument(from, id));

const MUTATING_STORE_OPERATIONS = new Set(['writeAt', 'writeAtomic', 'truncate', 'flush', 'move', 'copyIn', 'copy', 'remove']);

/**
 * A port that dies at the first operation `at` matches, as the process would: that operation fails (a write
 * after landing half its bytes), and so does every later one. `kill` releases the handles the dead
 * process held. With `fatal: false`, only the matching operation fails, so cleanup can still run.
 */
function crashingPort(port: IStorePort, at: (operation: string, target: string, mutatingCount: number) => boolean, fatal = true) {
    let crashed = false;
    let mutatingCount = 0;
    const shouldCrash = (operation: string, target: string) => {
        if (crashed) {
            return true;
        }
        if (MUTATING_STORE_OPERATIONS.has(operation)) {
            mutatingCount += 1;
        }
        return at(operation, target, mutatingCount);
    };
    const fail = (operation: string, target: string): never => {
        crashed = fatal;
        throw new Error(`${fatal ? 'crashed' : 'fault'} at ${operation} ${target}`);
    };
    const opened = new Set<IStoreFile>();
    const check = (operation: string, target: string) => {
        if (shouldCrash(operation, target)) {
            fail(operation, target);
        }
    };
    const wrap = (file: IStoreFile, target: string): IStoreFile => ({
        size: async () => (check('size', target), file.size()),
        readAt: async (offset, length) => (check('readAt', target), file.readAt(offset, length)),
        witness: async (length) => (check('witness', target), file.witness(length)),
        async writeAt(offset, bytes) {
            if (shouldCrash('writeAt', target)) {
                if (!crashed) {
                    await file.writeAt(offset, bytes.subarray(0, bytes.byteLength >> 1));
                }
                fail('writeAt', target);
            }
            await file.writeAt(offset, bytes);
        },
        truncate: async (length) => (check('truncate', target), file.truncate(length)),
        flush: async () => (check('flush', target), file.flush()),
        async close() {
            await file.close();
            opened.delete(file);
        },
    });
    const crashing: IStorePort = {
        list: async (dir) => (check('list', dir), port.list(dir)),
        read: async (target) => (check('read', target), port.read(target)),
        writeAtomic: async (target, bytes) => (check('writeAtomic', target), port.writeAtomic(target, bytes)),
        async open(target) {
            check('open', target);
            const file = await port.open(target);
            opened.add(file);
            return wrap(file, target);
        },
        copyIn: async (source, target, witness) => (check('copyIn', target), port.copyIn(source, target, witness)),
        copy: async (from, target) => (check('copy', target), port.copy(from, target)),
        move: async (from, target) => (check('move', target), port.move!(from, target)),
        remove: async (target) => (check('remove', target), port.remove(target)),
    };
    return {
        port: crashing,
        openHandles: () => opened.size,
        mutatingOperations: () => mutatingCount,
        hasCrashed: () => crashed,
        kill: () => Promise.all([...opened].map((file) => file.close().catch(() => undefined))),
    };
}

interface IMemoryStore {
    port: IStorePort;
    publication: IPublicationPort;
    clone(): IMemoryStore;
    writeDestination(destination: string, text: string): void;
    deleteDestination(destination: string): void;
    readDestination(destination: string): string | null;
}

function createMemoryStore(
    initialFiles = new Map<string, Uint8Array>(),
    initialDestinations = new Map<string, Uint8Array>(),
): IMemoryStore {
    const files = new Map<string, Uint8Array>([...initialFiles].map(([key, value]) => [key, value.slice()]));
    const destinations = new Map<string, Uint8Array>([...initialDestinations].map(([key, value]) => [key, value.slice()]));
    const requireBytes = (map: Map<string, Uint8Array>, key: string) => {
        const bytes = map.get(key);
        if (!bytes) {
            throw Object.assign(new Error(`ENOENT: ${key}`), { code: 'ENOENT' });
        }
        return bytes;
    };
    const openFileHandle = (target: string): IStoreFile => {
        const readAt = async (offset: number, length: number) => {
            const bytes = requireBytes(files, target);
            const start = Math.max(0, Math.min(offset, bytes.byteLength));
            const end = Math.max(start, Math.min(start + length, bytes.byteLength));
            return bytes.subarray(start, end).slice();
        };
        return {
            size: async () => requireBytes(files, target).byteLength,
            readAt,
            witness: (length) => contentWitness(length, readAt),
            async writeAt(offset, bytes) {
                const current = requireBytes(files, target);
                const end = offset + bytes.byteLength;
                const next = end > current.byteLength ? new Uint8Array(end) : current.slice();
                if (end > current.byteLength) {
                    next.set(current, 0);
                }
                next.set(bytes, offset);
                files.set(target, next);
            },
            async truncate(length) {
                const current = requireBytes(files, target);
                const next = new Uint8Array(length);
                next.set(current.subarray(0, Math.min(length, current.byteLength)), 0);
                files.set(target, next);
            },
            flush: async () => undefined,
            close: async () => undefined,
        };
    };
    const port: IStorePort = {
        async list(dir) {
            const prefix = `${dir}/`;
            const entries = new Set<string>();
            for (const key of files.keys()) {
                if (key.startsWith(prefix)) {
                    const rest = key.slice(prefix.length);
                    const slash = rest.indexOf('/');
                    entries.add(slash === -1 ? rest : rest.slice(0, slash));
                }
            }
            return [...entries];
        },
        read: async (target) => requireBytes(files, target).slice(),
        writeAtomic: async (target, bytes) => {
            files.set(target, bytes.slice());
        },
        open: async (target) => {
            if (!files.has(target)) {
                files.set(target, new Uint8Array(0));
            }
            return openFileHandle(target);
        },
        async copyIn(source, target, witness = false) {
            const bytes =
                typeof source === 'string' ? requireBytes(destinations, source).slice() : new Uint8Array(await source.arrayBuffer());
            files.set(target, bytes);
            return witness && typeof source !== 'string' ? witnessOf(bytes) : undefined;
        },
        copy: async (from, target) => {
            files.set(target, requireBytes(files, from).slice());
        },
        move: async (from, target) => {
            const bytes = destinations.get(from) ?? requireBytes(files, from);
            files.set(target, bytes.slice());
            destinations.delete(from);
            files.delete(from);
        },
        remove: async (target) => {
            files.delete(target);
            const prefix = `${target}/`;
            for (const key of [...files.keys()]) {
                if (key.startsWith(prefix)) {
                    files.delete(key);
                }
            }
        },
    };
    const witness = async (destination: string) => {
        const bytes = destinations.get(destination);
        return bytes ? witnessOf(bytes) : null;
    };
    const publication: IPublicationPort = {
        witness,
        source: async (destination) => destination,
        async publish(destination, source, expected, stage) {
            if (expected !== null && (await witness(destination)) !== expected) {
                return { status: 'conflict' };
            }
            const bytes = await source.file.readAt(0, source.length);
            const published = await witnessOf(bytes);
            await stage(published);
            destinations.set(destination, bytes.slice());
            return { status: 'published', witness: published };
        },
    };
    return {
        port,
        publication,
        clone: () => createMemoryStore(files, destinations),
        writeDestination: (destination, text) => {
            destinations.set(destination, encode(text));
        },
        deleteDestination: (destination) => {
            destinations.delete(destination);
        },
        readDestination: (destination) => {
            const bytes = destinations.get(destination);
            return bytes ? new TextDecoder().decode(bytes) : null;
        },
    };
}

const docDir = (doc: DocumentDirectory) => path.join(root, 'documents', doc.id);
const currentText = async (doc: DocumentDirectory) => new TextDecoder().decode(await doc.read(0, doc.state().current?.length ?? 0));

const emptyManifest = { version: 1, ext: 'pdf', next: 2, history: [] } satisfies IManifest;

async function persistManifest(id: string, manifest: unknown) {
    const directory = path.join(root, 'documents', id);
    await mkdir(directory, { recursive: true });
    const manifestPath = path.join(directory, 'manifest.json');
    await writeFile(manifestPath, JSON.stringify(manifest));
    return manifestPath;
}

async function crashDuring(
    doc: DocumentDirectory,
    at: (operation: string, target: string) => boolean,
    action: (crashed: DocumentDirectory) => Promise<unknown>,
    publication?: IPublicationPort,
) {
    await doc.close();
    const crash = crashingPort(createNodeStorePort(root), at);
    const crashed = await openDocument(store(crash.port, publication), doc.id);
    await expect(action(crashed)).rejects.toThrow('crashed at');
    await crash.kill();
}

describe('Node revision files', () => {
    it.each([false, true])('retains only read access between operations (existing: %s)', async (existing) => {
        const target = path.join(workDir, 'r1.pdf');
        if (existing) {
            await writeFile(target, 'old');
        }
        const realOpen = promises.open.bind(promises);
        const writers: Awaited<ReturnType<typeof promises.open>>[] = [];
        const opened = vi.spyOn(promises, 'open').mockImplementation(async (file, flags, mode) => {
            const handle = await realOpen(file, flags, mode);
            if (file === target && flags !== 'r') {
                writers.push(handle);
            }
            return handle;
        });
        let file: IStoreFile | undefined;
        const noWriters = () => expect(writers.map((handle) => handle.fd).filter((fd) => fd !== -1)).toEqual([]);
        try {
            file = await createNodeStorePort(workDir).open('r1.pdf');
            noWriters();
            await file.writeAt(0, encode('revision'));
            noWriters();
            await file.truncate(3);
            noWriters();
            await file.flush();
            noWriters();
            expect(await file.size()).toBe(3);
            expect(await file.readAt(0, 3)).toEqual(encode('rev'));
        } finally {
            await file?.close();
            opened.mockRestore();
        }
    });
});

describe('document directory', () => {
    let fixtureRoot = '';
    let destination = '';
    let toolOutput = '';
    let documentId = '';

    beforeAll(async () => {
        fixtureRoot = await mkdtemp(path.join(tmpdir(), 'document-store-fixture-'));
        destination = path.join(fixtureRoot, 'paper.pdf');
        toolOutput = path.join(fixtureRoot, 'tool-output.pdf');
        await Promise.all([writeFile(destination, 'v1'), writeFile(toolOutput, 'v2 from a tool')]);
        const doc = await createDocument(store(createNodeStorePort(fixtureRoot)), { ext: 'pdf', destination });
        documentId = doc.id;
        await doc.close();
    });

    afterAll(async () => {
        if (fixtureRoot) {
            await rm(fixtureRoot, { recursive: true, force: true });
        }
    });

    async function openDestinationFixture() {
        // The manifest points at the shared read-only input. Each test gets its own writable store.
        await cp(path.join(fixtureRoot, 'documents', documentId), path.join(root, 'documents', documentId), { recursive: true });
        return open(store(), documentId);
    }

    it('reads the destination until the first edit copies it in, and reopens what was committed', async () => {
        const doc = await openDestinationFixture();
        expect(doc.state()).toMatchObject({ current: null, baseline: await witnessOf(encode('v1')), dirty: false });
        expect(await readdir(docDir(doc))).toEqual(['manifest.json']);

        const appended = await doc.mutate(null, append(' +a'));
        expect(appended).toMatchObject({ status: 'committed', revision: { id: 2, file: 'r1.pdf', length: 5 } });
        expect(doc.state()).toMatchObject({ history: [{ id: 1, length: 2 }], dirty: true });
        await doc.close();

        const reopened = await open(store(), doc.id);
        expect(await currentText(reopened)).toBe('v1 +a');
        expect(await readFile(destination, 'utf8')).toBe('v1');
    });

    it('reads the new bytes under the new revision while the old revision file is closing', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['old']) });
        const file = doc.currentFile();
        const close = file.close.bind(file);
        let duringClose: { id: number | undefined; bytes: string } | undefined;
        vi.spyOn(file, 'close').mockImplementationOnce(async () => {
            try {
                duringClose = { id: doc.state().current?.id, bytes: await currentText(doc) };
            } finally {
                await close();
            }
        });

        await doc.mutate(1, rewrite('new'));
        expect(duringClose).toEqual({ id: 2, bytes: 'new' });
    });

    it('takes a file in as the first revision once the destination changed, and Save refuses to publish over it', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        const output = path.join(docDir(doc), '.tool-output.pdf');
        await writeFile(output, 'v2 from a tool');
        await writeFile(destination, 'changed elsewhere');

        expect(await doc.mutate(null, { kind: 'move', file: output, drafts: 'clear' })).toMatchObject({
            status: 'committed',
            revision: { id: 2 },
        });
        expect(await doc.save({ expected: 2 })).toEqual({ status: 'conflict' });
        expect(await readFile(destination, 'utf8')).toBe('changed elsewhere');
        expect(await currentText(doc)).toBe('v2 from a tool');
    });

    it('returns stale revisions and a changed destination as results', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        expect(await doc.mutate(7, append('x'))).toEqual({ status: 'stale-revision', current: null });

        await writeFile(destination, 'changed elsewhere');
        expect(await doc.mutate(null, append('x'))).toEqual({ status: 'conflict' });
        expect(await readdir(docDir(doc))).toEqual(['manifest.json']);
    });

    it('keeps the revisions the caller retains and the one the latest change replaced, and restores them without copying', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['aaaa']) });
        await doc.mutate(1, rewrite('bbbbbbbb'));
        await doc.mutate(2, rewrite('cccccccc'));
        expect(doc.state().history.map((revision) => revision.id)).toEqual([2]);
        expect((await readdir(docDir(doc))).sort()).toEqual(['manifest.json', 'r2.pdf', 'r3.pdf']);
        expect(await doc.restore(3, 1)).toMatchObject({ status: 'stale-revision' });

        await doc.retain([2, 3]);
        await doc.mutate(3, rewrite('dddd'));
        expect(
            doc
                .state()
                .history.map((revision) => revision.id)
                .sort(),
        ).toEqual([2, 3]);
        expect(await doc.restore(2, 2)).toMatchObject({ status: 'stale-revision' });
        await doc.restore(4, 2);
        expect(await currentText(doc)).toBe('bbbbbbbb');
        await doc.restore(2, 4);
        expect(await currentText(doc)).toBe('dddd');
        expect((await readdir(docDir(doc))).sort()).toEqual(['manifest.json', 'r2.pdf', 'r3.pdf', 'r4.pdf']);

        // A new edit after an undo: the caller drops the redo revision, and its file goes.
        await doc.restore(4, 3);
        await doc.retain([2, 3]);
        await doc.mutate(3, rewrite('eeee'));
        expect(
            doc
                .state()
                .history.map((revision) => revision.id)
                .sort(),
        ).toEqual([2, 3]);
        expect((await readdir(docDir(doc))).sort()).toEqual(['manifest.json', 'r2.pdf', 'r3.pdf', 'r5.pdf']);
        await doc.retain([]);
        expect((await readdir(docDir(doc))).sort()).toEqual(['manifest.json', 'r5.pdf']);
    });

    it('extends the file a caller appended to, and after an undo gives the redo revision a copy so the file holds what is current', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['base']) });
        const file = path.join(docDir(doc), 'r1.pdf');
        await writeFile(file, 'base+stale');
        expect(await doc.ownCurrentFile()).toMatchObject({ id: 1, length: 4 });
        expect(await readFile(file, 'utf8')).toBe('base');

        await writeFile(file, 'base+1');
        expect(await doc.mutate(1, { kind: 'extend', drafts: 'clear' })).toMatchObject({ revision: { id: 2, file: 'r1.pdf', length: 6 } });
        await doc.restore(2, 1);
        await doc.ownCurrentFile();
        expect(await readFile(file, 'utf8')).toBe('base');
        expect(doc.state().history).toMatchObject([{ id: 2, file: 'r3.pdf', length: 6 }]);
        await doc.restore(1, 2);
        expect(await currentText(doc)).toBe('base+1');

        // A writer that may still append to the file is left a file nobody reads.
        await writeFile(path.join(docDir(doc), 'r3.pdf'), 'base+1+late', { flag: 'w' });
        await doc.abandonCurrentFile();
        expect(doc.state().current).toMatchObject({ id: 2, file: 'r4.pdf', length: 6 });
        expect(await readFile(path.join(docDir(doc), 'r4.pdf'), 'utf8')).toBe('base+1');
    });
});

describe('revision-file error paths', () => {
    it('closes and removes an uncommitted destination copy when its final witness fails', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'original');
        const fault = crashingPort(createNodeStorePort(root), () => false);
        const publication = filePublication();
        const doc = await create(
            store(fault.port, {
                ...publication,
                async witness(target, content) {
                    if ((await fault.port.list('documents/witness-failure')).includes('r1.pdf')) {
                        throw new Error('final witness failed');
                    }
                    return publication.witness(target, content);
                },
            }),
            { ext: 'pdf', id: 'witness-failure', destination },
        );
        const manifest = await readFile(path.join(docDir(doc), 'manifest.json'));
        try {
            await expect(doc.materialize()).rejects.toThrow('final witness failed');
            expect.soft(fault.openHandles()).toBe(0);
            expect.soft(await readdir(docDir(doc))).toEqual(['manifest.json']);
            expect(await readFile(path.join(docDir(doc), 'manifest.json'))).toEqual(manifest);
            expect(await readFile(destination, 'utf8')).toBe('original');
        } finally {
            await doc.close();
            await fault.kill();
        }
    });

    it('refuses a short retained revision in the current file without closing its handle or changing bytes', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['base']) });
        await doc.mutate(1, append('+retained'));
        await doc.restore(2, 1);
        await doc.close();
        const revision = path.join(docDir(doc), 'r1.pdf');
        await truncate(revision, 4);
        const reopened = await open(store(), doc.id);
        const state = reopened.state();
        const manifest = await readFile(path.join(docDir(doc), 'manifest.json'));

        await expect.soft(reopened.restore(1, 2)).rejects.toThrow(/short/iu);
        expect.soft(reopened.state()).toEqual(state);
        expect.soft(await currentText(reopened)).toBe('base');
        expect.soft(await readFile(path.join(docDir(doc), 'manifest.json'))).toEqual(manifest);
        expect(await readFile(revision, 'utf8')).toBe('base');
    });
});

describe('recovery after a crash', () => {
    it.each(['missing', 'cut short'] as const)(
        'leaves a directory whose current revision file is %s as it is until the file is back',
        async (damage) => {
            const destination = path.join(workDir, 'report.pdf');
            await writeFile(destination, 'saved');
            const doc = await create(store(), { ext: 'pdf', destination });
            await doc.mutate(null, append('-edited'));
            await doc.close();
            const revision = path.join(docDir(doc), 'r1.pdf');
            const bytes = await readFile(revision);
            await (damage === 'missing' ? rm(revision) : truncate(revision, 3));
            const files = async () =>
                Promise.all((await readdir(docDir(doc))).sort().map(async (name) => [name, await readFile(path.join(docDir(doc), name))]));
            const before = await files();

            const damaged = await open(store(), doc.id);
            expect(damaged.state()).toMatchObject({ current: null, destination, dirty: true, damaged: true, drafts: undefined });
            await expect(damaged.mutate(null, append('-more'))).rejects.toThrow(DamagedDocumentError);
            await expect(damaged.setDrafts(null, { note: 'kept' })).rejects.toThrow(DamagedDocumentError);
            await expect(damaged.restore(null, 1)).rejects.toThrow(DamagedDocumentError);
            await expect(damaged.save({ expected: null })).rejects.toThrow(DamagedDocumentError);
            await damaged.close();
            expect(await files()).toEqual(before);
            expect(await readFile(destination, 'utf8')).toBe('saved');

            await writeFile(revision, bytes);
            const recovered = await open(store(), doc.id);
            expect(recovered.state()).toMatchObject({ dirty: true, damaged: false });
            expect(await currentText(recovered)).toBe('saved-edited');
        },
    );

    interface IJourneyExpectation {
        bytes: string;
        drafts?: unknown;
        dirty: boolean;
        published?: boolean;
        redoTarget?: { from: number; to: number; bytes: string };
    }

    interface IJourneyStep {
        run: (doc: DocumentDirectory) => Promise<unknown>;
        /** Allowed public outcomes if a crash occurs during this step (including post-commit/post-publish recovery). */
        allowedDuring: readonly IJourneyExpectation[];
        /** The acknowledged outcome once this step resolves without error or acknowledgmentError. */
        after: IJourneyExpectation;
    }

    interface ICrashJourney {
        name: string;
        expectedOperations: number;
        setup: () => Promise<{
            base: IMemoryStore;
            id: string;
            initial: IJourneyExpectation;
            publishedDestination: { path: string; text: string };
            originalDestination?: { path: string; text: string };
        }>;
        steps: () => readonly IJourneyStep[];
    }

    async function assertRecoveredInvariants(
        attempt: IMemoryStore,
        id: string,
        allowed: readonly IJourneyExpectation[],
        publishedDestination: { path: string; text: string },
        originalDestination?: { path: string; text: string },
    ) {
        const reopened = await openDocument({ port: attempt.port, publication: attempt.publication }, id);
        try {
            const state = reopened.state();
            expect(state.damaged).toBe(false);
            const readableBytes =
                state.current !== null
                    ? new TextDecoder().decode(await reopened.read(0, state.current.length))
                    : state.destination !== null
                      ? attempt.readDestination(state.destination)
                      : null;
            const publishedLanded = attempt.readDestination(publishedDestination.path) === publishedDestination.text;
            const matched = allowed.find(
                (expected) =>
                    readableBytes === expected.bytes &&
                    state.dirty === expected.dirty &&
                    Boolean(expected.published) === publishedLanded &&
                    JSON.stringify(state.drafts) === JSON.stringify(expected.drafts),
            );
            expect(
                matched !== undefined,
                `recovered state {bytes=${JSON.stringify(readableBytes)}, dirty=${String(state.dirty)}, published=${String(publishedLanded)}, drafts=${JSON.stringify(state.drafts)}} not in ${JSON.stringify(allowed)}`,
            ).toBe(true);
            if (publishedLanded) {
                expect(state.dirty).toBe(false);
                expect(state.destination).toBe(publishedDestination.path);
            }

            // Recovery leaves no orphaned revision or draft files in the persisted directory.
            const entries = (await attempt.port.list(`documents/${id}`)).sort();
            const referencedRevisions = new Set<string>();
            if (state.current !== null) {
                referencedRevisions.add(state.current.file);
            }
            for (const entry of state.history) {
                if ('file' in entry) {
                    referencedRevisions.add(entry.file);
                }
            }
            const draftFiles = entries.filter((name) => name.startsWith('drafts-'));
            expect(draftFiles).toHaveLength(state.drafts === undefined ? 0 : 1);
            expect(entries).toEqual(['manifest.json', ...referencedRevisions, ...draftFiles].sort());

            // Recovery truncates any torn half-written tail bytes past the longest named revision in the current file.
            if (state.current !== null) {
                const maxNamedLength = Math.max(
                    state.current.length,
                    ...state.history
                        .filter((entry): entry is typeof state.current => 'file' in entry && entry.file === state.current!.file)
                        .map((entry) => entry.length),
                );
                const file = await attempt.port.open(`documents/${id}/${state.current.file}`);
                try {
                    expect(await file.size()).toBe(maxNamedLength);
                } finally {
                    await file.close();
                }
            }

            if (originalDestination) {
                expect(attempt.readDestination(originalDestination.path)).toBe(originalDestination.text);
            }

            if (matched?.redoTarget) {
                await reopened.restore(matched.redoTarget.from, matched.redoTarget.to);
                expect(await currentText(reopened)).toBe(matched.redoTarget.bytes);
            }
        } finally {
            await reopened.close();
        }
    }

    const crashJourneys: readonly ICrashJourney[] = [
        {
            name: 'append + Save',
            expectedOperations: 11,
            async setup() {
                const base = createMemoryStore();
                base.writeDestination('/doc/paper.pdf', 'v1');
                const doc = await createDocument(
                    { port: base.port, publication: base.publication },
                    { ext: 'pdf', destination: '/doc/paper.pdf' },
                );
                await doc.setDrafts(null, { note: 'draft-1' });
                const id = doc.id;
                await doc.close();
                return {
                    base,
                    id,
                    initial: { bytes: 'v1', drafts: { note: 'draft-1' }, dirty: true },
                    publishedDestination: { path: '/doc/paper.pdf', text: 'v1+edit+save' },
                };
            },
            steps: () => {
                const initial = { bytes: 'v1', drafts: { note: 'draft-1' }, dirty: true };
                const afterAppend = { bytes: 'v1+edit', drafts: { note: 'draft-1' }, dirty: true };
                const afterSaveCommit = { bytes: 'v1+edit+save', drafts: undefined, dirty: true };
                const afterSavePublish = { bytes: 'v1+edit+save', drafts: undefined, dirty: false, published: true };
                return [
                    {
                        run: (doc) => doc.mutate(null, append('+edit', 'keep')),
                        allowedDuring: [initial, afterAppend],
                        after: afterAppend,
                    },
                    {
                        run: (doc) => doc.save({ expected: 2, commit: append('+save', 'clear') }),
                        allowedDuring: [afterAppend, afterSaveCommit, afterSavePublish],
                        after: afterSavePublish,
                    },
                ];
            },
        },
        {
            name: 'rewrite + undo + Save',
            expectedOperations: 15,
            async setup() {
                const base = createMemoryStore();
                base.writeDestination('/doc/paper.pdf', 'v1');
                const doc = await createDocument(
                    { port: base.port, publication: base.publication },
                    { ext: 'pdf', destination: '/doc/paper.pdf' },
                );
                const id = doc.id;
                await doc.close();
                return {
                    base,
                    id,
                    initial: { bytes: 'v1', drafts: undefined, dirty: false },
                    publishedDestination: { path: '/doc/paper.pdf', text: 'v2-rewritten' },
                };
            },
            steps: () => {
                const initial = { bytes: 'v1', drafts: undefined, dirty: false };
                const rev2 = { bytes: 'v2-rewritten', drafts: undefined, dirty: true };
                const rev2AfterUndo = {
                    bytes: 'v2-rewritten',
                    drafts: undefined,
                    dirty: true,
                    redoTarget: { from: 2, to: 4, bytes: 'v4-rewritten' },
                };
                const rev3 = { bytes: 'v3-rewritten', drafts: undefined, dirty: true };
                const rev4 = { bytes: 'v4-rewritten', drafts: undefined, dirty: true };
                const saved = { bytes: 'v2-rewritten', drafts: undefined, dirty: false, published: true };
                return [
                    {
                        run: (doc) => doc.mutate(null, rewrite('v2-rewritten')),
                        allowedDuring: [initial, rev2],
                        after: rev2,
                    },
                    {
                        run: (doc) => doc.retain([1, 2]),
                        allowedDuring: [rev2],
                        after: rev2,
                    },
                    {
                        run: (doc) => doc.mutate(2, rewrite('v3-rewritten')),
                        allowedDuring: [rev2, rev3],
                        after: rev3,
                    },
                    {
                        run: (doc) => doc.mutate(3, rewrite('v4-rewritten')),
                        allowedDuring: [rev3, rev4],
                        after: rev4,
                    },
                    {
                        run: (doc) => doc.restore(4, 2),
                        allowedDuring: [rev4, rev2AfterUndo],
                        after: rev2AfterUndo,
                    },
                    {
                        run: (doc) => doc.save({ expected: 2 }),
                        allowedDuring: [rev2AfterUndo, saved],
                        after: saved,
                    },
                ];
            },
        },
        {
            name: 'Save As to a new destination',
            expectedOperations: 8,
            async setup() {
                const base = createMemoryStore();
                base.writeDestination('/doc/original.pdf', 'v1');
                const doc = await createDocument(
                    { port: base.port, publication: base.publication },
                    { ext: 'pdf', destination: '/doc/original.pdf' },
                );
                await doc.setDrafts(null, { note: 'unsaved' });
                const id = doc.id;
                await doc.close();
                return {
                    base,
                    id,
                    initial: { bytes: 'v1', drafts: { note: 'unsaved' }, dirty: true },
                    publishedDestination: { path: '/doc/copy.pdf', text: 'v1+save-as' },
                    originalDestination: { path: '/doc/original.pdf', text: 'v1' },
                };
            },
            steps: () => {
                const initial = { bytes: 'v1', drafts: { note: 'unsaved' }, dirty: true };
                const committed = { bytes: 'v1+save-as', drafts: undefined, dirty: true };
                const published = { bytes: 'v1+save-as', drafts: undefined, dirty: false, published: true };
                return [
                    {
                        run: (doc) => doc.save({ expected: null, commit: append('+save-as', 'clear'), saveAs: '/doc/copy.pdf' }),
                        allowedDuring: [initial, committed, published],
                        after: published,
                    },
                ];
            },
        },
        {
            name: 'move as first revision + Save',
            expectedOperations: 6,
            async setup() {
                const base = createMemoryStore();
                base.writeDestination('/doc/paper.pdf', 'v1');
                base.writeDestination('/staged/tool-output.pdf', 'v2-moved');
                const doc = await createDocument(
                    { port: base.port, publication: base.publication },
                    { ext: 'pdf', destination: '/doc/paper.pdf' },
                );
                const id = doc.id;
                await doc.close();
                return {
                    base,
                    id,
                    initial: { bytes: 'v1', drafts: undefined, dirty: false },
                    publishedDestination: { path: '/doc/paper.pdf', text: 'v2-moved' },
                };
            },
            steps: () => {
                const initial = { bytes: 'v1', drafts: undefined, dirty: false };
                const afterMove = { bytes: 'v2-moved', drafts: undefined, dirty: true };
                const published = { bytes: 'v2-moved', drafts: undefined, dirty: false, published: true };
                return [
                    {
                        run: (doc) => doc.mutate(null, { kind: 'move', file: '/staged/tool-output.pdf', drafts: 'clear' }),
                        allowedDuring: [initial, afterMove],
                        after: afterMove,
                    },
                    {
                        run: (doc) => doc.save({ expected: 2 }),
                        allowedDuring: [afterMove, published],
                        after: published,
                    },
                ];
            },
        },
    ];

    it.each(crashJourneys)('recovers public invariants at every mutating crash point for $name', async (journey) => {
        const { base, id, publishedDestination, originalDestination } = await journey.setup();
        const steps = journey.steps();

        // Dry run once to count total mutating store operations N for this fixed journey.
        const dryStore = base.clone();
        const counter = crashingPort(dryStore.port, () => false);
        const dryDoc = await openDocument({ port: counter.port, publication: dryStore.publication }, id);
        for (const step of steps) {
            await step.run(dryDoc);
        }
        expect(dryStore.readDestination(publishedDestination.path)).toBe(publishedDestination.text);
        expect(dryDoc.state().dirty).toBe(false);
        expect(dryDoc.state().destination).toBe(publishedDestination.path);
        await dryDoc.close();
        const totalMutatingOps = counter.mutatingOperations();
        expect(totalMutatingOps).toBe(journey.expectedOperations);

        for (let targetOp = 1; targetOp <= totalMutatingOps; targetOp += 1) {
            const attempt = base.clone();
            const crash = crashingPort(
                attempt.port,
                (operation, _target, mutatingCount) => MUTATING_STORE_OPERATIONS.has(operation) && mutatingCount === targetOp,
            );
            const doc = await openDocument({ port: crash.port, publication: attempt.publication }, id);
            let allowedAtCrash: readonly IJourneyExpectation[] = [steps[0]!.after];
            let stopped = false;
            try {
                for (const step of steps) {
                    allowedAtCrash = step.allowedDuring;
                    const result = await step.run(doc);
                    if (
                        crash.hasCrashed() ||
                        (typeof result === 'object' &&
                            result !== null &&
                            'acknowledgmentError' in result &&
                            result.acknowledgmentError !== undefined)
                    ) {
                        stopped = true;
                        break;
                    }
                }
            } catch {
                stopped = true;
            }
            expect(stopped || crash.hasCrashed()).toBe(true);
            await crash.kill();

            await assertRecoveredInvariants(attempt, id, allowedAtCrash, publishedDestination, originalDestination);
        }
    });

    it('continues from the manifest a failed replace left on disk, so the next append cannot overwrite committed bytes', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['base']) });
        await doc.close();
        const port = createNodeStorePort(root);
        let manifestWrite: 'lands then fails' | 'fails' | 'unreadable' = 'lands then fails';
        const flaky: IStorePort = {
            ...port,
            async writeAtomic(target, bytes) {
                if (!target.endsWith('manifest.json')) {
                    return port.writeAtomic(target, bytes);
                }
                if (manifestWrite === 'lands then fails') {
                    await port.writeAtomic(target, bytes);
                }
                throw new Error(`manifest write ${manifestWrite}`);
            },
            read: async (target) =>
                manifestWrite === 'unreadable' && target.endsWith('manifest.json') ? Promise.reject(new Error('EIO')) : port.read(target),
        };
        const live = await open(store(flaky), doc.id);

        // The rename landed and the directory flush failed: the disk names AAA.
        await expect(live.mutate(1, append('AAA'))).rejects.toThrow('lands then fails');
        expect(live.state().current).toMatchObject({ id: 2, length: 7 });
        // The next append starts after AAA; its own manifest write fails before landing.
        manifestWrite = 'fails';
        await expect(live.mutate(2, append('BBB'))).rejects.toThrow('fails');
        expect(live.state().current).toMatchObject({ id: 2, length: 7 });
        manifestWrite = 'unreadable';
        await expect(live.mutate(2, append('CCC'))).rejects.toThrow('unreadable');
        await expect(live.mutate(2, append('DDD'))).rejects.toThrow('open it again');
        await live.close();

        // The failed append('BBB') left 3 uncommitted bytes past 'baseAAA' on disk; reopening physically truncates r1.pdf.
        expect((await stat(path.join(docDir(doc), 'r1.pdf'))).size).toBe(10);
        const reopened = await open(store(), doc.id);
        expect(await currentText(reopened)).toBe('baseAAA');
        expect((await stat(path.join(docDir(doc), 'r1.pdf'))).size).toBe(7);
    });

    it('commits the drafts a mutation replaces or clears with its bytes, and only those', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['base']) });
        await doc.setDrafts(1, { note: 'first' });
        await crashDuring(
            doc,
            (operation, target) => operation === 'writeAtomic' && target.endsWith('manifest.json'),
            (crashed) => crashed.mutate(1, append('+note', { replace: { note: 'second' } })),
        );
        expect((await readdir(docDir(doc))).filter((name) => name.startsWith('drafts-'))).toHaveLength(2);

        const reopened = await open(store(), doc.id);
        expect(reopened.state()).toMatchObject({ current: { id: 1 }, drafts: { note: 'first' } });
        expect((await readdir(docDir(doc))).filter((name) => name.startsWith('drafts-'))).toHaveLength(1);
        await reopened.mutate(1, append('+note', { replace: { note: 'second' } }));
        expect(reopened.state()).toMatchObject({ current: { id: 2 }, drafts: { note: 'second' } });
        await reopened.mutate(2, append('+more'));
        expect(reopened.state().drafts).toBeUndefined();
        expect((await readdir(docDir(doc))).sort()).toEqual(['manifest.json', 'r1.pdf']);
    });

    it.each([
        ['the new bytes', 'old new', true],
        ['the old bytes', 'old', false],
        ['foreign bytes', 'foreign', false],
    ])('settles a publish that crashed before its acknowledgement, with the destination holding %s', async (_label, onDisk, adopted) => {
        const destination = '/doc/paper.pdf';
        const mem = createMemoryStore();
        mem.writeDestination(destination, 'old');
        const doc = await createDocument({ port: mem.port, publication: mem.publication }, { ext: 'pdf', destination });
        await doc.mutate(null, append(' new'));

        let published = false;
        await doc.close();
        const crash = crashingPort(
            mem.port,
            (operation, target) => published && operation === 'writeAtomic' && target.endsWith('manifest.json'),
        );
        const publication: IPublicationPort = {
            ...mem.publication,
            async publish(dest, source, expected, stage, reserve) {
                const outcome = await mem.publication.publish(dest, source, expected, stage, reserve);
                published = true;
                return outcome;
            },
        };
        const crashed = await openDocument({ port: crash.port, publication }, doc.id);
        const unacknowledged = await crashed.save({ expected: 2 });
        expect(unacknowledged).toMatchObject({
            status: 'saved',
            externalWriteCommitted: true,
            pendingPublish: { destination, witness: await witnessOf(encode('old new')) },
        });
        expect(unacknowledged.status === 'saved' && unacknowledged.acknowledgmentError).toBeInstanceOf(Error);
        await crash.kill();
        expect(mem.readDestination(destination)).toBe('old new');
        mem.writeDestination(destination, onDisk);

        const reopened = await openDocument({ port: mem.port, publication: mem.publication }, doc.id);
        try {
            expect(reopened.snapshot().pendingPublish).toBeUndefined();
            expect(reopened.state()).toMatchObject({
                baseline: await witnessOf(encode(adopted ? 'old new' : 'old')),
                dirty: !adopted,
            });
            const saved = await reopened.save({ expected: 2 });
            expect(saved.status).toBe(onDisk === 'foreign' ? 'conflict' : 'saved');
            expect(mem.readDestination(destination)).toBe(onDisk === 'foreign' ? 'foreign' : 'old new');
        } finally {
            await reopened.close();
        }
    });

    it('verifies bounded BFS save, Save As, foreign-writer, unreadability, recovery, and collection invariants (VSTACK-4 #2107)', async () => {
        const PATH_A = '/doc/a.pdf';
        const PATH_B = '/doc/b.pdf';
        const DOC_ID = 'bfs-model-doc';
        const MAX_DEPTH = 4;
        const MAX_FAULTS = 1;
        const MAX_FOREIGN = 1;
        const MAX_UNREADABLE = 1;
        const MAX_STATES = 2_000;

        type TPublishFault =
            | 'none'
            | 'crash-after-stage'
            | 'crash-after-write-before-ack'
            | 'crash-mid-replace-gap'
            | 'foreign-before-check'
            | 'foreign-during-replace'
            | 'foreign-after-write';

        interface IModelNode {
            mem: IMemoryStore;
            acceptedBytes: string;
            acceptedDrafts: { note: string } | undefined;
            backups: ReadonlyMap<string, string>;
            keptOriginals: ReadonlyMap<string, string>;
            foreignPaths: ReadonlyMap<string, string>;
            unreadableA: boolean;
            faultsUsed: number;
            foreignUsed: number;
            unreadableUsed: number;
            depth: number;
            trace: readonly string[];
        }

        const canonicalManifest = (manifest: IManifest) => {
            const identityMap = new Map<string, string>();
            const normIdentity = (id: string | undefined) => {
                if (id === undefined) {
                    return undefined;
                }
                let mapped = identityMap.get(id);
                if (mapped === undefined) {
                    mapped = `ti1:${identityMap.size}`;
                    identityMap.set(id, mapped);
                }
                return mapped;
            };
            return JSON.stringify({
                ...manifest,
                destinationTextIdentity: normIdentity(manifest.destinationTextIdentity),
                current: manifest.current ? { ...manifest.current, textIdentity: normIdentity(manifest.current.textIdentity) } : undefined,
                history: manifest.history.map((rev) => ({ ...rev, textIdentity: normIdentity(rev.textIdentity) })),
                drafts: manifest.drafts ? 'drafts-norm.json' : undefined,
            });
        };

        const stateKey = async (node: IModelNode) => {
            const raw = await node.mem.port.read(`documents/${DOC_ID}/manifest.json`);
            const manifest = decodeManifest(raw);
            const backups = [...node.backups.entries()].sort(([l], [r]) => l.localeCompare(r));
            const kept = [...node.keptOriginals.entries()].sort(([l], [r]) => l.localeCompare(r));
            const foreign = [...node.foreignPaths.entries()].sort(([l], [r]) => l.localeCompare(r));
            return JSON.stringify([
                canonicalManifest(manifest),
                node.mem.readDestination(PATH_A),
                node.mem.readDestination(PATH_B),
                backups,
                kept,
                foreign,
                node.unreadableA,
                node.faultsUsed,
                node.foreignUsed,
                node.unreadableUsed,
                node.acceptedBytes,
                node.acceptedDrafts ?? null,
            ]);
        };

        const makeStoreFor = (
            mem: IMemoryStore,
            backups: Map<string, string>,
            keptOriginals: Map<string, string>,
            foreignPaths: Map<string, string>,
            unreadableA: boolean,
            fault: TPublishFault = 'none',
        ) => {
            let failNextManifestWrite = false;
            const port: IStorePort = {
                ...mem.port,
                writeAtomic: async (target, bytes) => {
                    if (failNextManifestWrite && target.endsWith('manifest.json')) {
                        failNextManifestWrite = false;
                        throw new Error('ENOSPC: ack failed');
                    }
                    return mem.port.writeAtomic(target, bytes);
                },
            };
            const readWitness = async (destination: string) => {
                if (unreadableA && destination === PATH_A) {
                    throw new Error('EACCES: destination unreadable');
                }
                return mem.publication.witness(destination);
            };
            const publication: IPublicationPort = {
                witness: readWitness,
                async settle(record) {
                    if (unreadableA && record.destination === PATH_A) {
                        throw new Error('EACCES: destination unreadable');
                    }
                    // P5: restore an owned backup left when a crash occurred during a replacement gap.
                    if (mem.readDestination(record.destination) === null && backups.has(record.destination)) {
                        mem.writeDestination(record.destination, backups.get(record.destination)!);
                        backups.delete(record.destination);
                    }
                    return mem.publication.witness(record.destination);
                },
                async source(destination) {
                    if (unreadableA && destination === PATH_A) {
                        throw new Error('EACCES: destination unreadable');
                    }
                    return mem.publication.source(destination);
                },
                async publish(destination, source, expected, stage, reserve) {
                    if (unreadableA && destination === PATH_A) {
                        throw new Error('EACCES: destination unreadable');
                    }
                    if (fault === 'foreign-before-check') {
                        mem.writeDestination(destination, 'foreign-ext');
                        foreignPaths.set(destination, 'foreign-ext');
                    }
                    if (expected !== null && (await readWitness(destination)) !== expected) {
                        return { status: 'conflict' };
                    }
                    const bytes = await source.file.readAt(0, source.length);
                    const published = await witnessOf(bytes);
                    await reserve?.(`${destination}.0123456789abcdef.tmp`);
                    await stage(published);
                    if (fault === 'crash-after-stage') {
                        throw new Error('crash after stage');
                    }
                    if (fault === 'crash-mid-replace-gap') {
                        const displaced = mem.readDestination(destination);
                        if (displaced !== null) {
                            backups.set(destination, displaced);
                            mem.deleteDestination(destination);
                        }
                        throw new Error('crash mid replace gap');
                    }
                    // P4 post-check displacement (desktop destinationBackupPath): foreign writer writes after check,
                    // replacement installs EVB bytes and preserves the displaced foreign bytes as `(original)`.
                    if (fault === 'foreign-during-replace' && expected !== null) {
                        const keptPath = `${destination} (original)`;
                        keptOriginals.set(destination, 'foreign-displaced');
                        mem.writeDestination(destination, new TextDecoder().decode(bytes));
                        foreignPaths.delete(destination);
                        return { status: 'published', witness: published, keptOriginal: keptPath };
                    }
                    mem.writeDestination(destination, new TextDecoder().decode(bytes));
                    foreignPaths.delete(destination);
                    if (fault === 'foreign-after-write') {
                        mem.writeDestination(destination, 'foreign-after');
                        foreignPaths.set(destination, 'foreign-after');
                        return { status: 'conflict' };
                    }
                    if (fault === 'crash-after-write-before-ack') {
                        failNextManifestWrite = true;
                    }
                    return { status: 'published', witness: published };
                },
            };
            return { port, publication };
        };

        const assertCollectionInvariants = async (node: IModelNode) => {
            const rawManifest = decodeManifest(await node.mem.port.read(`documents/${DOC_ID}/manifest.json`));
            const dirty =
                rawManifest.drafts !== undefined ||
                rawManifest.pendingPublish !== undefined ||
                rawManifest.unsettled !== undefined ||
                (rawManifest.current !== undefined && rawManifest.current.witness !== rawManifest.baseline);

            // P3a: held directory is never removed.
            {
                const clone = node.mem.clone();
                const res = await collectDocuments({ port: clone.port, publication: clone.publication }, async () => null);
                expect(res.held, node.trace.join(' -> ')).toContain(DOC_ID);
                expect(res.removed, node.trace.join(' -> ')).toEqual([]);
            }

            // P3b: unheld dirty/unsettled directory is kept as unsaved; unheld clean unreferenced directory is removed.
            {
                const clone = node.mem.clone();
                const res = await collectDocuments({ port: clone.port, publication: clone.publication }, async () => () => undefined);
                if (dirty) {
                    expect(res.unsaved, node.trace.join(' -> ')).toContain(DOC_ID);
                    expect(res.removed, node.trace.join(' -> ')).toEqual([]);
                } else {
                    expect(res.removed, node.trace.join(' -> ')).toContain(DOC_ID);
                }
            }

            // P3c: unreadable checkpoint keeps even a clean unreferenced directory.
            {
                const clone = node.mem.clone();
                await clone.port.writeAtomic('workspaces/corrupt-window.json', encode('{bad json'));
                const res = await collectDocuments({ port: clone.port, publication: clone.publication }, async () => () => undefined);
                expect(res.removed, node.trace.join(' -> ')).toEqual([]);
                expect(res.unreadable, node.trace.join(' -> ')).toHaveLength(1);
            }

            // P3d: unreadable manifest keeps its directory and reports unreadable.
            {
                const clone = node.mem.clone();
                await clone.port.writeAtomic(`documents/${DOC_ID}/manifest.json`, encode('{bad manifest'));
                const res = await collectDocuments({ port: clone.port, publication: clone.publication }, async () => () => undefined);
                expect(res.removed, node.trace.join(' -> ')).toEqual([]);
                expect(
                    res.unreadable.some((entry) => entry.directory === DOC_ID),
                    node.trace.join(' -> '),
                ).toBe(true);
            }
        };

        // Seed initial state.
        const initialMem = createMemoryStore();
        initialMem.writeDestination(PATH_A, 'v1');
        const seedDoc = await createDocument(
            { port: initialMem.port, publication: initialMem.publication },
            { id: DOC_ID, ext: 'pdf', destination: PATH_A },
        );
        await seedDoc.close();

        const rootNode: IModelNode = {
            mem: initialMem,
            acceptedBytes: 'v1',
            acceptedDrafts: undefined,
            backups: new Map(),
            keptOriginals: new Map(),
            foreignPaths: new Map(),
            unreadableA: false,
            faultsUsed: 0,
            foreignUsed: 0,
            unreadableUsed: 0,
            depth: 0,
            trace: ['init'],
        };

        const visited = new Set<string>([await stateKey(rootNode)]);
        const queue: IModelNode[] = [rootNode];
        let transitionsChecked = 0;
        const reached = {
            cleanSaved: 0,
            saveAsAdopted: 0,
            plainConflictOnForeign: 0,
            foreignDuringReplaceKept: 0,
            foreignAfterWriteConflict: 0,
            replaceGapRestored: 0,
            unreadableRetainedPending: 0,
            unsettledCreated: 0,
            explicitReopenEnqueued: 0,
        };

        const assertStateInvariants = async (node: IModelNode) => {
            const label = node.trace.join(' -> ');
            const rawManifest = decodeManifest(await node.mem.port.read(`documents/${DOC_ID}/manifest.json`));
            // P5: PATH_A is either present or backed by an identifiable owned backup.
            expect(
                node.mem.readDestination(PATH_A) !== null || node.backups.has(PATH_A),
                `P5 violated at ${label}: PATH_A missing with no owned backup`,
            ).toBe(true);

            // P1 & P6: verify reopen on a cloned store without mutating node; check recovery idempotence.
            const verifyClone = node.mem.clone();
            const verifyBackups = new Map(node.backups);
            const verifyKept = new Map(node.keptOriginals);
            const verifyForeign = new Map(node.foreignPaths);
            const verifyStore = makeStoreFor(verifyClone, verifyBackups, verifyKept, verifyForeign, node.unreadableA);
            const reopened = await openDocument(verifyStore, DOC_ID);
            let firstManifestAfterReopen = '';
            try {
                const state = reopened.state();
                expect(state.damaged, label).toBe(false);
                // P1: admitted working bytes & drafts survive.
                const readableBytes =
                    state.current !== null
                        ? new TextDecoder().decode(await reopened.read(0, state.current.length))
                        : state.destination !== null
                          ? verifyClone.readDestination(state.destination)
                          : null;
                expect(readableBytes, `P1 bytes violated at ${label}`).toBe(node.acceptedBytes);
                expect(state.drafts, `P1 drafts violated at ${label}`).toEqual(node.acceptedDrafts);

                // P5: once readable, any replacement-gap backup for PATH_A is restored on reopen.
                if (!node.unreadableA && node.backups.has(PATH_A)) {
                    expect(verifyClone.readDestination(PATH_A), `P5 restore violated at ${label}`).toBe(node.backups.get(PATH_A));
                    expect(verifyBackups.has(PATH_A), label).toBe(false);
                    reached.replaceGapRestored += 1;
                }

                // P6: readable paths settle cleanly; unreadable PATH_A retains its pending/unsettled record.
                const snapshot = reopened.snapshot();
                if (!node.unreadableA) {
                    expect(snapshot.pendingPublish, `P6 pendingPublish leaked at ${label}`).toBeUndefined();
                    expect(snapshot.unsettled, `P6 unsettled leaked at ${label}`).toBeUndefined();
                    if (rawManifest.pendingPublish?.destination === PATH_B && state.destination === PATH_B) {
                        reached.saveAsAdopted += 1;
                    }
                } else if (
                    rawManifest.pendingPublish?.destination === PATH_A ||
                    rawManifest.unsettled?.some((entry) => entry.destination === PATH_A)
                ) {
                    const retained =
                        snapshot.pendingPublish?.destination === PATH_A ||
                        Boolean(snapshot.unsettled?.some((entry) => entry.destination === PATH_A));
                    expect(retained, `P6 dropped unreadable record at ${label}`).toBe(true);
                    reached.unreadableRetainedPending += 1;
                    if (snapshot.unsettled && snapshot.unsettled.length > 0) {
                        reached.unsettledCreated += 1;
                    }
                }

                // No orphaned revision or draft files remain after reopen.
                const entries = (await verifyClone.port.list(`documents/${DOC_ID}`)).sort();
                const kept = new Set<string>(['manifest.json']);
                if (state.current !== null) {
                    kept.add(state.current.file);
                }
                for (const item of state.history) {
                    if ('file' in item) {
                        kept.add(item.file);
                    }
                }
                if (snapshot.drafts !== undefined) {
                    kept.add(snapshot.drafts);
                }
                expect(entries, `orphan files at ${label}`).toEqual([...kept].sort());
                firstManifestAfterReopen = canonicalManifest(snapshot);
            } finally {
                await reopened.close();
            }

            // P6 idempotence: reopening a second time yields the exact same canonical manifest.
            const reopenedTwice = await openDocument(verifyStore, DOC_ID);
            try {
                expect(canonicalManifest(reopenedTwice.snapshot()), `P6 idempotence at ${label}`).toBe(firstManifestAfterReopen);
            } finally {
                await reopenedTwice.close();
            }

            // P6 recovery after unreadability clears: once PATH_A becomes readable again, retained unsettled records settle cleanly.
            if (node.unreadableA && rawManifest.unsettled && rawManifest.unsettled.length > 0) {
                const readableClone = node.mem.clone();
                const readableBackups = new Map(node.backups);
                const readableKept = new Map(node.keptOriginals);
                const readableForeign = new Map(node.foreignPaths);
                const readableStore = makeStoreFor(readableClone, readableBackups, readableKept, readableForeign, false);
                const recovered = await openDocument(readableStore, DOC_ID);
                try {
                    expect(recovered.snapshot().unsettled, `P6 unsettled not cleared at ${label}`).toBeUndefined();
                    expect(recovered.snapshot().pendingPublish, `P6 pending not cleared at ${label}`).toBeUndefined();
                    if (node.backups.has(PATH_A)) {
                        expect(readableClone.readDestination(PATH_A)).toBe(node.backups.get(PATH_A));
                    }
                } finally {
                    await recovered.close();
                }
            }

            await assertCollectionInvariants(node);
        };

        await assertStateInvariants(rootNode);

        const enqueueIfNew = async (candidate: IModelNode) => {
            transitionsChecked += 1;
            const key = await stateKey(candidate);
            if (visited.has(key)) {
                return;
            }
            expect(visited.size).toBeLessThan(MAX_STATES);
            visited.add(key);
            await assertStateInvariants(candidate);
            if (candidate.depth < MAX_DEPTH) {
                queue.push(candidate);
            }
        };

        while (queue.length > 0) {
            const node = queue.shift()!;
            if (node.depth >= MAX_DEPTH) {
                continue;
            }

            // 1. Mutate (append bytes, keeping drafts) -> P1/P2 (becomes dirty).
            {
                const mem = node.mem.clone();
                const backups = new Map(node.backups);
                const keptOriginals = new Map(node.keptOriginals);
                const foreignPaths = new Map(node.foreignPaths);
                const st = makeStoreFor(mem, backups, keptOriginals, foreignPaths, node.unreadableA);
                const doc = await openDocument(st, DOC_ID);
                let result: Awaited<ReturnType<DocumentDirectory['mutate']>> | undefined;
                let caught: unknown;
                try {
                    const expected = doc.state().current?.id ?? null;
                    result = await doc.mutate(expected, append('+e', 'keep'));
                } catch (error) {
                    caught = error;
                }
                const dirtyAfter = doc.state().dirty;
                await doc.close().catch(() => undefined);
                if (caught !== undefined) {
                    expect(node.unreadableA, `unexpected edit error at ${node.trace.join(' -> ')}`).toBe(true);
                    expect((caught as Error).message).toBe('EACCES: destination unreadable');
                } else if (result!.status === 'committed') {
                    expect(dirtyAfter).toBe(true);
                    await enqueueIfNew({
                        mem,
                        acceptedBytes: `${node.acceptedBytes}+e`,
                        acceptedDrafts: node.acceptedDrafts,
                        backups,
                        keptOriginals,
                        foreignPaths,
                        unreadableA: node.unreadableA,
                        faultsUsed: node.faultsUsed,
                        foreignUsed: node.foreignUsed,
                        unreadableUsed: node.unreadableUsed,
                        depth: node.depth + 1,
                        trace: [...node.trace, 'edit'],
                    });
                } else {
                    // Unmaterialized append against externally modified destination returns conflict without losing bytes.
                    expect(result!.status).toBe('conflict');
                }
            }

            // 2. Set durable drafts.
            if (node.acceptedDrafts === undefined) {
                const mem = node.mem.clone();
                const backups = new Map(node.backups);
                const keptOriginals = new Map(node.keptOriginals);
                const foreignPaths = new Map(node.foreignPaths);
                const st = makeStoreFor(mem, backups, keptOriginals, foreignPaths, node.unreadableA);
                const doc = await openDocument(st, DOC_ID);
                const nextDrafts = { note: `d${node.depth + 1}` };
                const stored = await doc.setDrafts(doc.state().current?.id ?? null, nextDrafts);
                const dirtyAfter = doc.state().dirty;
                await doc.close();
                expect(stored.status).toBe('stored');
                expect(dirtyAfter).toBe(true);
                await enqueueIfNew({
                    mem,
                    acceptedBytes: node.acceptedBytes,
                    acceptedDrafts: nextDrafts,
                    backups,
                    keptOriginals,
                    foreignPaths,
                    unreadableA: node.unreadableA,
                    faultsUsed: node.faultsUsed,
                    foreignUsed: node.foreignUsed,
                    unreadableUsed: node.unreadableUsed,
                    depth: node.depth + 1,
                    trace: [...node.trace, 'draft'],
                });
            }

            // 3. Plain Save (clean or with bounded publish fault / foreign race).
            const plainFaults: readonly TPublishFault[] =
                node.faultsUsed < MAX_FAULTS
                    ? [
                          'none',
                          'crash-after-stage',
                          'crash-after-write-before-ack',
                          'crash-mid-replace-gap',
                          ...(node.foreignUsed < MAX_FOREIGN
                              ? (['foreign-before-check', 'foreign-during-replace', 'foreign-after-write'] as const)
                              : []),
                      ]
                    : ['none'];

            for (const fault of plainFaults) {
                const mem = node.mem.clone();
                const backups = new Map(node.backups);
                const keptOriginals = new Map(node.keptOriginals);
                const foreignPaths = new Map(node.foreignPaths);
                const st = makeStoreFor(mem, backups, keptOriginals, foreignPaths, node.unreadableA, fault);
                const doc = await openDocument(st, DOC_ID);
                const beforeForeignA = foreignPaths.get(PATH_A);
                const stateBefore = doc.state();
                const expected = stateBefore.current?.id ?? null;
                const hadDirtyBytes = stateBefore.current !== null && stateBefore.current.witness !== stateBefore.baseline;
                const destBefore = stateBefore.destination;
                let res: Awaited<ReturnType<DocumentDirectory['save']>> | undefined;
                let caught: unknown;
                try {
                    res = await doc.save({ expected });
                } catch (error) {
                    caught = error;
                }
                const stateAfter = doc.state();
                await doc.close().catch(() => undefined);

                const stepLabel = [...node.trace, `save(${fault})`].join(' -> ');
                if (caught !== undefined) {
                    const message = caught instanceof Error ? caught.message : String(caught);
                    const expectedUnreadable = node.unreadableA && destBefore === PATH_A && message === 'EACCES: destination unreadable';
                    const expectedStageCrash = fault === 'crash-after-stage' && message === 'crash after stage';
                    const expectedGapCrash = fault === 'crash-mid-replace-gap' && message === 'crash mid replace gap';
                    expect(
                        expectedUnreadable || expectedStageCrash || expectedGapCrash,
                        `unexpected save throw at ${stepLabel}: ${message}`,
                    ).toBe(true);
                } else {
                    // P4: plain Save with dirty bytes must never overwrite an existing foreign edit on PATH_A.
                    if (destBefore === PATH_A && beforeForeignA !== undefined && hadDirtyBytes) {
                        expect(res!.status, `P4 violated on ${stepLabel}`).toBe('conflict');
                        expect(mem.readDestination(PATH_A)).toBe(beforeForeignA);
                        reached.plainConflictOnForeign += 1;
                    }
                    if (fault === 'foreign-during-replace' && hadDirtyBytes && beforeForeignA === undefined) {
                        expect(res!.status, `P4 displacement on ${stepLabel}`).toBe('saved');
                        expect(res!.status === 'saved' && res!.keptOriginal).toBe(`${destBefore} (original)`);
                        expect(keptOriginals.get(destBefore!)).toBe('foreign-displaced');
                        reached.foreignDuringReplaceKept += 1;
                    }
                    if (fault === 'foreign-after-write' && hadDirtyBytes && res!.status === 'conflict') {
                        reached.foreignAfterWriteConflict += 1;
                    }
                    if (res!.status === 'saved' && res!.acknowledgmentError === undefined) {
                        // P2: clean saved result means dirty clears (when no drafts remain) and admitted witness matches baseline & destination.
                        if (stateAfter.drafts === undefined) {
                            expect(stateAfter.dirty, `P2 dirty at ${stepLabel}`).toBe(false);
                        }
                        if (hadDirtyBytes && stateAfter.destination !== null) {
                            expect(mem.readDestination(stateAfter.destination), `P2 dest bytes at ${stepLabel}`).toBe(node.acceptedBytes);
                            expect(stateAfter.current?.witness, `P2 witness at ${stepLabel}`).toBe(stateAfter.baseline);
                            reached.cleanSaved += 1;
                        }
                    }
                }
                const usedFault = fault !== 'none' ? 1 : 0;
                const usedForeign =
                    fault === 'foreign-before-check' || fault === 'foreign-during-replace' || fault === 'foreign-after-write' ? 1 : 0;
                await enqueueIfNew({
                    mem,
                    acceptedBytes: node.acceptedBytes,
                    acceptedDrafts: node.acceptedDrafts,
                    backups,
                    keptOriginals,
                    foreignPaths,
                    unreadableA: node.unreadableA,
                    faultsUsed: node.faultsUsed + usedFault,
                    foreignUsed: node.foreignUsed + usedForeign,
                    unreadableUsed: node.unreadableUsed,
                    depth: node.depth + 1,
                    trace: [...node.trace, `save(${fault})`],
                });
            }

            // 4. Save As to PATH_B (clean or with bounded publish fault).
            const saveAsFaults: readonly TPublishFault[] =
                node.faultsUsed < MAX_FAULTS ? ['none', 'crash-after-stage', 'crash-after-write-before-ack'] : ['none'];

            for (const fault of saveAsFaults) {
                const mem = node.mem.clone();
                const backups = new Map(node.backups);
                const keptOriginals = new Map(node.keptOriginals);
                const foreignPaths = new Map(node.foreignPaths);
                const st = makeStoreFor(mem, backups, keptOriginals, foreignPaths, node.unreadableA, fault);
                const doc = await openDocument(st, DOC_ID);
                const expected = doc.state().current?.id ?? null;
                const pathABefore = mem.readDestination(PATH_A);
                let res: Awaited<ReturnType<DocumentDirectory['save']>> | undefined;
                let caught: unknown;
                try {
                    res = await doc.save({ expected, saveAs: PATH_B });
                } catch (error) {
                    caught = error;
                }
                const stateAfter = doc.state();
                const acceptedBytesAfter =
                    stateAfter.current !== null
                        ? new TextDecoder().decode(await doc.read(0, stateAfter.current.length))
                        : node.acceptedBytes;
                await doc.close().catch(() => undefined);

                const stepLabel = [...node.trace, `saveAsB(${fault})`].join(' -> ');
                // P4: Save As to PATH_B must never alter PATH_A.
                expect(mem.readDestination(PATH_A), `P4 Save As altered PATH_A at ${stepLabel}`).toBe(pathABefore);
                if (caught !== undefined) {
                    const message = caught instanceof Error ? caught.message : String(caught);
                    if (fault === 'crash-after-write-before-ack' && (!node.unreadableA || stateAfter.current !== null)) {
                        expect(caught, stepLabel).toBeInstanceOf(SavePublicationError);
                        expect((caught as SavePublicationError).externalWriteCommitted, stepLabel).toBe(true);
                    } else {
                        const expectedUnreadable =
                            node.unreadableA && stateAfter.current === null && message === 'EACCES: destination unreadable';
                        const expectedStageCrash = fault === 'crash-after-stage' && message === 'crash after stage';
                        expect(expectedUnreadable || expectedStageCrash, `unexpected saveAsB throw at ${stepLabel}: ${message}`).toBe(true);
                    }
                } else if (res!.status === 'saved' && res!.acknowledgmentError === undefined) {
                    expect(stateAfter.destination, stepLabel).toBe(PATH_B);
                    expect(mem.readDestination(PATH_B), stepLabel).toBe(acceptedBytesAfter);
                    expect(stateAfter.current?.witness, stepLabel).toBe(stateAfter.baseline);
                }
                await enqueueIfNew({
                    mem,
                    acceptedBytes: acceptedBytesAfter,
                    acceptedDrafts: node.acceptedDrafts,
                    backups,
                    keptOriginals,
                    foreignPaths,
                    unreadableA: node.unreadableA,
                    faultsUsed: node.faultsUsed + (fault === 'none' ? 0 : 1),
                    foreignUsed: node.foreignUsed,
                    unreadableUsed: node.unreadableUsed,
                    depth: node.depth + 1,
                    trace: [...node.trace, `saveAsB(${fault})`],
                });
            }

            // 5. Explicit crash+reopen transition when pendingPublish/unsettled exists so post-recovery states feed further transitions.
            {
                const rawManifest = decodeManifest(await node.mem.port.read(`documents/${DOC_ID}/manifest.json`));
                if (rawManifest.pendingPublish !== undefined || rawManifest.unsettled !== undefined) {
                    const mem = node.mem.clone();
                    const backups = new Map(node.backups);
                    const keptOriginals = new Map(node.keptOriginals);
                    const foreignPaths = new Map(node.foreignPaths);
                    const st = makeStoreFor(mem, backups, keptOriginals, foreignPaths, node.unreadableA);
                    const doc = await openDocument(st, DOC_ID);
                    await doc.close();
                    reached.explicitReopenEnqueued += 1;
                    await enqueueIfNew({
                        mem,
                        acceptedBytes: node.acceptedBytes,
                        acceptedDrafts: node.acceptedDrafts,
                        backups,
                        keptOriginals,
                        foreignPaths,
                        unreadableA: node.unreadableA,
                        faultsUsed: node.faultsUsed,
                        foreignUsed: node.foreignUsed,
                        unreadableUsed: node.unreadableUsed,
                        depth: node.depth + 1,
                        trace: [...node.trace, 'reopen'],
                    });
                }
            }

            // 6. External foreign overwrite on PATH_A.
            if (node.foreignUsed < MAX_FOREIGN && !node.unreadableA && node.mem.readDestination(PATH_A) !== null) {
                const mem = node.mem.clone();
                const backups = new Map(node.backups);
                const keptOriginals = new Map(node.keptOriginals);
                const foreignPaths = new Map(node.foreignPaths);
                mem.writeDestination(PATH_A, 'foreign-a');
                foreignPaths.set(PATH_A, 'foreign-a');
                const rawManifest = decodeManifest(await mem.port.read(`documents/${DOC_ID}/manifest.json`));
                if (rawManifest.current !== undefined) {
                    await enqueueIfNew({
                        mem,
                        acceptedBytes: node.acceptedBytes,
                        acceptedDrafts: node.acceptedDrafts,
                        backups,
                        keptOriginals,
                        foreignPaths,
                        unreadableA: node.unreadableA,
                        faultsUsed: node.faultsUsed,
                        foreignUsed: node.foreignUsed + 1,
                        unreadableUsed: node.unreadableUsed,
                        depth: node.depth + 1,
                        trace: [...node.trace, 'foreignWriteA'],
                    });
                }
            }

            // 7. Toggle PATH_A unreadability (exercises pendingPublish/unsettled retention across unreadable destination).
            if (node.unreadableUsed < MAX_UNREADABLE || node.unreadableA) {
                const nextUnreadable = !node.unreadableA;
                await enqueueIfNew({
                    mem: node.mem.clone(),
                    acceptedBytes: node.acceptedBytes,
                    acceptedDrafts: node.acceptedDrafts,
                    backups: new Map(node.backups),
                    keptOriginals: new Map(node.keptOriginals),
                    foreignPaths: new Map(node.foreignPaths),
                    unreadableA: nextUnreadable,
                    faultsUsed: node.faultsUsed,
                    foreignUsed: node.foreignUsed,
                    unreadableUsed: node.unreadableUsed + (nextUnreadable ? 1 : 0),
                    depth: node.depth + 1,
                    trace: [...node.trace, nextUnreadable ? 'unreadableA' : 'readableA'],
                });
            }
        }

        // Bounded coverage assertion (Time Budget Rule 5): exact deterministic state count + non-vacuity checks.
        expect(visited.size).toBe(737);
        expect(visited.size).toBeLessThanOrEqual(MAX_STATES);
        expect(transitionsChecked).toBeGreaterThan(visited.size);
        expect(reached.cleanSaved).toBeGreaterThan(0);
        expect(reached.saveAsAdopted).toBeGreaterThan(0);
        expect(reached.plainConflictOnForeign).toBeGreaterThan(0);
        expect(reached.foreignDuringReplaceKept).toBeGreaterThan(0);
        expect(reached.foreignAfterWriteConflict).toBeGreaterThan(0);
        expect(reached.replaceGapRestored).toBeGreaterThan(0);
        expect(reached.unreadableRetainedPending).toBeGreaterThan(0);
        expect(reached.unsettledCreated).toBeGreaterThan(0);
        expect(reached.explicitReopenEnqueued).toBeGreaterThan(0);
    });
});

describe('save', () => {
    it('commits pending edits, publishes them, and is clean until the next edit', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        await doc.setDrafts(null, { note: 'unsaved' });
        // Drafts alone copy nothing: they apply to the destination.
        expect(doc.state()).toMatchObject({ current: null, drafts: { note: 'unsaved' }, dirty: true });
        expect((await readdir(docDir(doc))).filter((name) => name.startsWith('r'))).toEqual([]);

        const saved = await doc.save({ expected: null, commit: append('+note') });
        expect(saved).toMatchObject({ status: 'saved', revision: { id: 2 } });
        expect(await readFile(destination, 'utf8')).toBe('v1+note');
        expect(doc.state()).toMatchObject({ drafts: undefined, dirty: false });
        expect(await doc.save({ expected: 2 })).toMatchObject({ status: 'saved' });

        await doc.restore(2, 1);
        expect(doc.state().dirty).toBe(true);
        await doc.restore(1, 2);
        expect(doc.state().dirty).toBe(false);
    });

    it('takes an unchanged copy a reader made after the caller read no bytes as the revision it saves, and nothing else', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        const { byteRevision } = doc.state();
        const reading = doc.materialize();
        expect(await doc.save({ expected: null, byteRevision, commit: append('+note') })).toMatchObject({
            status: 'saved',
            revision: { id: 2 },
        });
        expect(await reading).toMatchObject({ id: 1 });
        expect(await readFile(destination, 'utf8')).toBe('v1+note');

        // An edit queued first changes the bytes: the caller's `null` is stale, and the destination keeps that edit only.
        const edited = await create(store(), { ext: 'pdf', destination });
        const before = edited.state().byteRevision;
        const editing = edited.mutate(null, rewrite('v2'));
        expect(await edited.save({ expected: null, byteRevision: before })).toMatchObject({ status: 'stale-revision', current: { id: 2 } });
        await editing;
        expect(await readFile(destination, 'utf8')).toBe('v1+note');
        // Without the byte revision the caller read, `null` meets revision 1 as stale too.
        const unguarded = await create(store(), { ext: 'pdf', destination });
        await unguarded.materialize();
        expect(await unguarded.save({ expected: null })).toMatchObject({ status: 'stale-revision', current: { id: 1 } });
    });

    it('builds a Save of drafts without bytes on a destination changed since, refuses it, and Save As rescues the edit', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        await doc.setDrafts(null, { note: 'unsaved' });
        await writeFile(path.join(workDir, 'foreign.pdf'), 'foreign v2');
        await rename(path.join(workDir, 'foreign.pdf'), destination);

        // Readers never meet bytes the person has not seen; a Save builds on them as they are now.
        expect(await doc.materialize()).toBeNull();
        expect(await doc.materialize(true)).toMatchObject({ id: 1, witness: undefined });
        expect(await doc.setDrafts(null, { note: 'stale against foreign bytes' })).toEqual({
            status: 'stale-revision',
            current: expect.objectContaining({ id: 1, witness: undefined }),
        });
        expect(await doc.save({ expected: 1, commit: append('+note') })).toEqual({ status: 'conflict' });
        expect(await readFile(destination, 'utf8')).toBe('foreign v2');
        const copy = path.join(workDir, 'copy.pdf');
        expect(await doc.save({ expected: 2, saveAs: copy })).toMatchObject({ status: 'saved' });
        expect(await readFile(copy, 'utf8')).toBe('foreign v2+note');
        expect(await readFile(destination, 'utf8')).toBe('foreign v2');
    });

    it('records the file a publish stages beside the destination before it exists, and drops the record when the publish fails first', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const temp = path.join(workDir, '.0123456789abcdef.tmp');
        const recorded: unknown[] = [];
        const publication: IPublicationPort = {
            ...filePublication(),
            async publish(_destination, _source, _expected, _stage, reserve) {
                await reserve?.(temp);
                recorded.push(JSON.parse(await readFile(path.join(docDir(doc), 'manifest.json'), 'utf8')).pendingPublish);
                throw new Error('copy failed');
            },
        };
        const doc = await create(store(undefined, publication), { ext: 'pdf', destination });
        await expect(doc.save({ expected: null, commit: rewrite('v2') })).rejects.toThrow('copy failed');
        expect(recorded).toEqual([{ destination, temp }]);
        expect(doc.state()).toMatchObject({ current: { id: 2 } });
        expect(doc.snapshot().pendingPublish).toBeUndefined();
    });

    it.each([false, true])(
        "keeps the destination's bytes for undo when a Save replaces it or a Save As rebinds it (Save As: %s)",
        async (saveAs) => {
            const destination = path.join(workDir, 'paper.pdf');
            await writeFile(destination, 'v1');
            const doc = await create(store(), { ext: 'pdf', destination });
            await doc.mutate(null, rewrite('v2'));
            await doc.retain([1]);
            const copy = path.join(workDir, 'copy.pdf');
            expect(await doc.save({ expected: 2, ...(saveAs ? { saveAs: copy } : {}) })).toMatchObject({ status: 'saved' });
            expect(await readFile(saveAs ? copy : destination, 'utf8')).toBe('v2');
            await doc.close();

            const reopened = await open(store(), doc.id);
            expect(await reopened.restore(2, 1)).toMatchObject({ status: 'committed', revision: { id: 1 } });
            expect(await currentText(reopened)).toBe('v1');
            expect(reopened.state().dirty).toBe(true);
        },
    );
});

describe('fork', () => {
    it('clones the current bytes, destination, baseline and drafts into an independent directory', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const source = await create(store(), { ext: 'pdf', destination });
        await source.mutate(null, append('+a'));
        await source.mutate(2, append('+redo'));
        await source.restore(3, 2);
        await source.setDrafts(2, { note: 'unsaved' });

        const fork = keep(await forkDocument(store(), source.id));
        expect(fork.id).not.toBe(source.id);
        expect(fork.state()).toMatchObject({
            current: { id: 2, length: 4 },
            history: [],
            destination,
            baseline: await witnessOf(encode('v1')),
            drafts: { note: 'unsaved' },
            dirty: true,
        });
        expect(await currentText(fork)).toBe('v1+a');

        await fork.mutate(2, append('+fork'));
        expect(await currentText(fork)).toBe('v1+a+fork');
        expect(await currentText(source)).toBe('v1+a');
        expect(source.state()).toMatchObject({ current: { id: 2 }, drafts: { note: 'unsaved' } });
        await fork.close();
        expect(await currentText(await open(store(), fork.id))).toBe('v1+a+fork');
        expect(await source.save({ expected: 2 })).toMatchObject({ status: 'saved' });
        expect(await readFile(destination, 'utf8')).toBe('v1+a');
    });
});

describe('document manifest schema', () => {
    const current = { id: 2, file: 'r2.pdf', length: 1, witness: 'edited', textIdentity: 'ti1:edited-token' };
    const original = { id: 1, witness: 'original' } as const;
    const redo = { id: 3, file: 'r3.pdf', length: 1 };
    const publication = { destination: 'paper.pdf', witness: 'published', temp: 'paper.tmp', baseline: 'original' };
    const manifest = {
        ...emptyManifest,
        next: 4,
        current,
        history: [original, redo],
        drafts: 'drafts-note.json',
        unsettled: [publication],
    } satisfies IManifest;
    const invalidPublication = { ...publication, temp: 42 };

    it('accepts both history entry shapes and a complete interrupted publication', () => {
        expect(decodeManifest(encode(JSON.stringify(manifest)))).toEqual(manifest);
    });

    it.each([
        ['an unexpected current filename', { current: { ...current, file: 'unexpected.pdf' } }],
        ['version 2', { version: 2 }],
        ['an unexpected drafts filename', { drafts: 'unexpected.pdf' }],
        ['a string-coercible drafts filename', { drafts: ['drafts-note.json'] }],
        ['an invalid unsettled entry', { unsettled: [invalidPublication] }],
        ['a valid and an invalid unsettled entry', { unsettled: [publication, invalidPublication] }],
        ['a bad history item', { history: [original, { ...redo, length: -1 }] }],
        ['a non-string witness', { current: { ...current, witness: 42 } }],
        ['a non-string identity', { current: { ...current, textIdentity: 42 } }],
        ['a singleton current filename array', { current: { ...current, file: ['r2.pdf'] } }],
        ['a string-coercible extension', { ext: ['pdf'] }],
    ])('rejects a manifest with %s', (_defect, fields) => {
        expect(() => decodeManifest(encode(JSON.stringify({ ...manifest, ...fields })))).toThrow();
    });
});

describe('workspace checkpoints and collection', () => {
    it('removes clean unreferenced directories and what an interrupted open left, and keeps all other unsaved work', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'v1');
        const [unreferenced, referenced, held, openOnly, decrypted, drafted, edited] = await Promise.all([
            create(store(), { ext: 'pdf', destination }),
            create(store(), { ext: 'pdf', destination }),
            create(store(), { ext: 'pdf', destination }),
            create(store(), { ext: 'pdf', source: new Blob(['new']), openOnly: true }),
            create(store(), { ext: 'pdf', destination }),
            create(store(), { ext: 'pdf', source: new Blob(['new']) }),
            create(store(), { ext: 'pdf', source: new Blob(['new']) }),
        ]);
        // An open's own rewrite (decrypting, normalizing) marks itself `openOnly`, so an interrupted open can be collected.
        await decrypted.mutate(null, { ...rewrite('decrypted'), openOnly: true });
        await drafted.setDrafts(1, { note: 'committed before any checkpoint named it' });
        await edited.mutate(1, append('+1'));
        await edited.mutate(2, append('+2'));
        const port = createNodeStorePort(root);
        await writeWorkspaceCheckpoint(port, 'window-1', {
            tabs: { a: { directory: referenced.id, view: { page: 3 } }, b: { directory: referenced.id, view: { page: 9 } } },
            layout: { panes: [['a', 'b']] },
        });
        expect((await readWorkspaceCheckpoints(port)).get('window-1')?.tabs.b).toEqual({ directory: referenced.id, view: { page: 9 } });

        await writeFile(path.join(root, 'workspaces', 'window-2.json'), '{"version":1,"tabs":{"a":{}}}');
        await writeFile(path.join(root, 'workspaces', 'window-1.json.crashed.tmp'), '{"version":1');
        const hold = async (id: string) => (id === held.id ? null : () => {});
        const unsaved = [openOnly.id, decrypted.id, drafted.id, edited.id].sort();
        const sorted = (result: { removed: string[]; unsaved: string[] }) => ({
            removed: result.removed.sort(),
            unsaved: result.unsaved.sort(),
        });
        // An unreadable checkpoint might name anything: nothing goes.
        expect(sorted(await collectDocuments(store(port), hold))).toEqual({ removed: [], unsaved });

        await removeWorkspaceCheckpoint(port, 'window-2');
        expect(sorted(await collectDocuments(store(port), hold))).toEqual({
            removed: [unreferenced.id, openOnly.id, decrypted.id].sort(),
            unsaved: [drafted.id, edited.id].sort(),
        });
        expect((await readdir(path.join(root, 'documents'))).sort()).toEqual([referenced.id, held.id, drafted.id, edited.id].sort());
        expect(await readdir(path.join(root, 'workspaces'))).toEqual(['window-1.json']);
    });

    it('returns a directory another window holds as held, not as clean, and keeps it', async () => {
        const doc = await create(store(), { ext: 'pdf', source: new Blob(['new']) });
        await doc.setDrafts(1, { note: 'unsaved in a window that holds it' });
        await doc.close();
        const port = createNodeStorePort(root);
        const result = await collectDocuments(store(port), async () => null);
        expect(result).toMatchObject({ removed: [], unsaved: [], held: [doc.id] });
        expect(await readdir(path.join(root, 'documents'))).toEqual([doc.id]);
    });

    it('keeps redo bytes after undoing to an open-only revision', async () => {
        const docStore = store();
        const doc = await create(docStore, { ext: 'pdf', source: new Blob(['opened']), openOnly: true });
        expect(await doc.mutate(1, rewrite('user edit'))).toMatchObject({ status: 'committed', revision: { id: 2 } });
        expect(await doc.restore(2, 1)).toMatchObject({ status: 'committed', revision: { id: 1, openOnly: true } });
        await doc.close();

        expect(await collectDocuments(docStore, async () => () => {})).toEqual({
            removed: [],
            unsaved: [doc.id],
            held: [],
            unreadable: [],
        });
        expect(await readFile(path.join(docDir(doc), 'r2.pdf'), 'utf8')).toBe('user edit');
    });

    it.each([
        ['drafts', { drafts: 'drafts-note.json' }],
        ['an unresolved publication', { pendingPublish: { destination: 'paper.pdf', witness: 'published' } }],
    ])('collects a destination-only document with %s as unsaved', async (_reason, fields) => {
        const manifestPath = await persistManifest('destination-only', {
            ...emptyManifest,
            destination: 'paper.pdf',
            baseline: 'original',
            ...fields,
        });
        if ('drafts' in fields) {
            await writeFile(path.join(path.dirname(manifestPath), fields.drafts), '{}');
        }

        expect(await collectDocuments(store(), async () => () => {})).toMatchObject({ removed: [], unsaved: ['destination-only'] });
        expect(await readdir(path.join(root, 'documents'))).toEqual(['destination-only']);
    });

    it.each([
        ['only the latest pending publication', { pendingPublish: { destination: 'paper.pdf', witness: 'published' } }],
        [
            'only an earlier unsettled publication',
            { unsettled: [{ destination: 'paper.pdf', witness: 'published', baseline: 'original' }] },
        ],
    ])('keeps clean current bytes when %s remains', async (_reason, fields) => {
        const manifestPath = await persistManifest('clean-bytes', {
            ...emptyManifest,
            current: { id: 1, file: 'r1.pdf', length: 4, witness: 'base' },
            destination: 'paper.pdf',
            baseline: 'base',
            ...fields,
        });
        const revisionPath = path.join(path.dirname(manifestPath), 'r1.pdf');
        await writeFile(revisionPath, 'base');

        expect(await collectDocuments(store(), async () => () => {})).toMatchObject({ removed: [], unsaved: ['clean-bytes'] });
        expect(await readFile(revisionPath, 'utf8')).toBe('base');
    });

    it('reports a schema-invalid manifest and preserves its directory', async () => {
        const manifest = { ...emptyManifest, current: { id: 1, file: 'unexpected.pdf', length: 4 } };
        const manifestPath = await persistManifest('unknown-manifest', manifest);
        const revisionPath = path.join(path.dirname(manifestPath), 'unexpected.pdf');
        await writeFile(revisionPath, 'edit');

        expect(await collectDocuments(store(), async () => () => {})).toEqual({
            removed: [],
            unsaved: [],
            held: [],
            unreadable: [{ path: 'documents/unknown-manifest/manifest.json', directory: 'unknown-manifest', error: expect.any(Error) }],
        });
        expect(JSON.parse(await readFile(manifestPath, 'utf8'))).toEqual(manifest);
        expect(await readFile(revisionPath, 'utf8')).toBe('edit');
    });

    it.each([
        ['write', (port: IStorePort) => writeWorkspaceCheckpoint(port, 'bad window', { tabs: {}, layout: null })],
        ['remove', (port: IStorePort) => removeWorkspaceCheckpoint(port, 'bad window')],
    ])('rejects an invalid checkpoint window id before %s', (_operation, changeCheckpoint) => {
        const writeAtomic = vi.fn<IStorePort['writeAtomic']>().mockResolvedValue(undefined);
        const remove = vi.fn<IStorePort['remove']>().mockResolvedValue(undefined);
        const port = { ...createNodeStorePort(root), writeAtomic, remove };

        expect(() => changeCheckpoint(port)).toThrow('Invalid window id');
        expect(writeAtomic).not.toHaveBeenCalled();
        expect(remove).not.toHaveBeenCalled();
    });

    it('ignores a valid checkpoint payload under an invalid filename', async () => {
        const port = createNodeStorePort(root);
        await port.writeAtomic('workspaces/bad name.json', encode(JSON.stringify({ version: 1, tabs: {}, layout: null })));
        const unreadable: IUnreadableEntry[] = [];

        expect(await readWorkspaceCheckpoints(port, unreadable)).toEqual(new Map());
        expect(unreadable).toEqual([]);
    });

    it('reports an unsupported checkpoint envelope and preserves a clean directory it might name', async () => {
        const docStore = store();
        const doc = await create(docStore, { ext: 'pdf', source: new Blob(['saved']), imported: true });
        expect(doc.state().dirty).toBe(false);
        await doc.close();
        const checkpointPath = 'workspaces/window-1.json';
        await docStore.port.writeAtomic(checkpointPath, encode(JSON.stringify({ version: 2, tabs: {}, layout: null })));
        const unreadable: IUnreadableEntry[] = [];

        expect(await readWorkspaceCheckpoints(docStore.port, unreadable)).toEqual(new Map([['window-1', null]]));
        expect(unreadable).toEqual([{ path: checkpointPath, error: expect.any(Error) }]);
        expect(await collectDocuments(docStore, async () => () => {})).toEqual({ removed: [], unsaved: [], held: [], unreadable });
        expect(await readFile(path.join(docDir(doc), 'r1.pdf'), 'utf8')).toBe('saved');
    });

    it('preserves an unnamed first byte edit (next: 3, no drafts, no publish) and older ambiguous dirty manifests when checkpoint naming fails', async () => {
        const destination = path.join(workDir, 'paper.pdf');
        await writeFile(destination, 'original-pdf');
        const port = createNodeStorePort(root);
        const docStore = store(port);

        // Fault-injected checkpoint write fails, yet the first byte edit still commits (next: 3, 0 drafts, 0 publish records).
        const failingCheckpointPort: IStorePort = {
            ...port,
            writeAtomic: async (target, bytes) => {
                if (target.startsWith('workspaces/')) {
                    throw new Error('Injected checkpoint write failure');
                }
                return port.writeAtomic(target, bytes);
            },
        };
        const firstAppend = await create(docStore, { ext: 'pdf', destination });
        await expect(
            writeWorkspaceCheckpoint(failingCheckpointPort, 'window-1', {
                tabs: { [firstAppend.id]: { directory: firstAppend.id, view: null } },
                layout: null,
            }),
        ).rejects.toThrow('Injected checkpoint write failure');
        await firstAppend.mutate(null, append('+first-edit'));
        const firstAppendSnap = firstAppend.snapshot();
        expect(firstAppendSnap.next).toBe(3);
        expect(firstAppendSnap.drafts).toBeUndefined();
        expect(firstAppendSnap.pendingPublish).toBeUndefined();
        expect(firstAppendSnap.unsettled).toBeUndefined();
        expect(firstAppendSnap.current?.openOnly).toBeUndefined();

        const firstRewrite = await create(docStore, { ext: 'pdf', destination });
        await firstRewrite.mutate(null, rewrite('first-rewrite'));

        // A subsequent open-time repair on an already-edited document must never downgrade it to openOnly.
        const repairedAfterEdit = await create(docStore, { ext: 'pdf', destination });
        await repairedAfterEdit.mutate(null, append('+user-edit'));
        await repairedAfterEdit.mutate(2, { ...rewrite('repaired-user-edit'), openOnly: true });
        expect(repairedAfterEdit.snapshot().current?.openOnly).toBeUndefined();

        // Older ambiguous dirty manifest from a previous build (no `openOnly` field, next: 3, no drafts/publish).
        const legacyAmbiguous = await create(docStore, { ext: 'pdf', destination });
        await legacyAmbiguous.mutate(null, rewrite('legacy-unsaved'));
        const legacySnap = legacyAmbiguous.snapshot();
        expect(legacySnap.next).toBe(3);
        expect(legacySnap.current?.openOnly).toBeUndefined();
        const openOnlyInterrupted = await create(docStore, { ext: 'pdf', destination });
        await openOnlyInterrupted.mutate(null, { ...rewrite('decrypted-open-only'), openOnly: true });

        await Promise.all([firstAppend, firstRewrite, repairedAfterEdit, legacyAmbiguous, openOnlyInterrupted].map((doc) => doc.close()));

        const result = await collectDocuments(docStore, async () => () => {});
        expect(result.removed).toEqual([openOnlyInterrupted.id]);
        expect(result.unsaved.sort()).toEqual([firstAppend.id, firstRewrite.id, repairedAfterEdit.id, legacyAmbiguous.id].sort());

        const reopened = await open(docStore, firstAppend.id);
        expect(await currentText(reopened)).toBe('original-pdf+first-edit');
    });

    it('preserves a signed-original sidecar written for a document opened mid-collection', async () => {
        const basePort = createNodeStorePort(root);
        const orphanSidecar = 'signed-originals/orphan-doc.json';
        await basePort.writeAtomic(orphanSidecar, encode(JSON.stringify({ sourceRef: 'browser://documents/orphan' })));

        const concurrentDocId = 'concurrent-signed-doc';
        const concurrentSidecar = `signed-originals/${concurrentDocId}.json`;
        let injectedConcurrentDoc = false;
        const racingPort: IStorePort = {
            ...basePort,
            list: async (dir) => {
                const entries = await basePort.list(dir);
                if (dir === 'documents' && !injectedConcurrentDoc) {
                    injectedConcurrentDoc = true;
                    const created = await create(store(basePort), {
                        ext: 'pdf',
                        id: concurrentDocId,
                        source: new Blob(['signed-working-copy']),
                    });
                    await created.close();
                    await basePort.writeAtomic(concurrentSidecar, encode(JSON.stringify({ sourceRef: 'browser://documents/signed' })));
                }
                return entries;
            },
        };

        await collectDocuments(store(racingPort), async () => () => {});

        expect(injectedConcurrentDoc).toBe(true);
        expect(await basePort.list('signed-originals')).toEqual([`${concurrentDocId}.json`]);
        expect(await basePort.list('documents')).toContain(concurrentDocId);
        expect(new TextDecoder().decode(await basePort.read(concurrentSidecar))).toContain('browser://documents/signed');
    });
});

describe('node store port', () => {
    it('publishes on Windows without opening directories for flush', async () => {
        const open = vi.spyOn(promises, 'open');
        vi.stubGlobal('process', { ...process, platform: 'win32' });
        try {
            await createNodeStorePort(root).writeAtomic('documents/a/manifest.json', encode('{}'));
            expect(await readFile(path.join(root, 'documents', 'a', 'manifest.json'), 'utf8')).toBe('{}');
            expect(open).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/manifest\.json\..+\.tmp$/u), 'wx');
        } finally {
            open.mockRestore();
            vi.unstubAllGlobals();
        }
    });

    it('creates missing directories when Node names the first one differently, as Windows does', async () => {
        const mkdir = promises.mkdir.bind(promises);
        const spy = vi.spyOn(promises, 'mkdir').mockImplementation((async (dir: string, options?: { recursive?: boolean }) => {
            const first = await mkdir(dir, options);
            return typeof first === 'string' ? `\\\\?\\${first}` : first;
        }) as typeof promises.mkdir);
        try {
            await createNodeStorePort(root).writeAtomic('documents/a/manifest.json', encode('{}'));
        } finally {
            spy.mockRestore();
        }
        expect(await readFile(path.join(root, 'documents', 'a', 'manifest.json'), 'utf8')).toBe('{}');
    });
});

it.each(['size', 'truncate'])('#1609 closes a fork copy when its %s fails', async (operation) => {
    const fault = crashingPort(
        createNodeStorePort(root),
        (op, target) => op === operation && target === 'documents/failed-fork/r1.pdf',
        false,
    );
    const doc = await create(store(fault.port), { ext: 'pdf', source: new Blob(['base']) });
    await writeFile(path.join(docDir(doc), 'r1.pdf'), 'base+uncommitted tail');
    const manifest = await readFile(path.join(docDir(doc), 'manifest.json'));
    try {
        await expect(forkDocument(store(fault.port), doc.id, 'failed-fork')).rejects.toThrow(`fault at ${operation}`);
        expect.soft(await currentText(doc)).toBe('base');
        expect.soft(await readFile(path.join(docDir(doc), 'manifest.json'))).toEqual(manifest);
        await doc.close();
        expect(fault.openHandles()).toBe(0);
    } finally {
        await doc.close();
        await fault.kill();
    }
});

it('accepts drafts expecting null after unchanged baseline materialization and rejects them after a mutation or undo', async () => {
    const unchangedPath = path.join(workDir, 'unchanged.pdf');
    await writeFile(unchangedPath, 'v1');
    const unchanged = await create(store(), { ext: 'pdf', destination: unchangedPath });
    const initialGuard = {
        byteRevision: unchanged.state().byteRevision,
        baseline: unchanged.state().baseline,
        foreignStaged: unchanged.state().current?.foreign === 'staged',
    };
    expect(unchanged.state().current).toBeNull();
    expect(await unchanged.materialize()).toMatchObject({ id: 1, witness: initialGuard.baseline });
    expect(await unchanged.setDrafts(null, { note: 'with guard' }, initialGuard)).toMatchObject({ status: 'stored', revision: { id: 1 } });
    expect(await unchanged.setDrafts(null, { note: 'desktop symmetry' })).toMatchObject({ status: 'stored', revision: { id: 1 } });
    expect(unchanged.state().drafts).toEqual({ note: 'desktop symmetry' });

    // Any actual revision advance (or rewrite + undo returning to 1) must be rejected as stale.
    expect(await unchanged.mutate(1, append('+v2'))).toMatchObject({ status: 'committed', revision: { id: 2 } });
    expect(await unchanged.setDrafts(null, { note: 'stale rev2' }, initialGuard)).toMatchObject({
        status: 'stale-revision',
        current: { id: 2 },
    });
    expect(await unchanged.restore(2, 1)).toMatchObject({ status: 'committed', revision: { id: 1 } });
    expect(await unchanged.setDrafts(null, { note: 'stale after undo' }, initialGuard)).toMatchObject({
        status: 'stale-revision',
        current: { id: 1 },
    });
});

it('rejects drafts queued behind a Save As that adopted externally modified bytes', async () => {
    const replacedPath = path.join(workDir, 'replaced.pdf');
    const copyPath = path.join(workDir, 'replaced-copy.pdf');
    await writeFile(replacedPath, 'v1');
    const replaced = await create(store(), { ext: 'pdf', destination: replacedPath });
    const originalGuard = {
        byteRevision: replaced.state().byteRevision,
        baseline: replaced.state().baseline,
        foreignStaged: replaced.state().current?.foreign === 'staged',
    };
    await writeFile(path.join(workDir, 'foreign-next.pdf'), 'foreign v2');
    await rename(path.join(workDir, 'foreign-next.pdf'), replacedPath);
    const queuedSaveAs = replaced.save({ expected: null, saveAs: copyPath });
    expect(replaced.state().current).toBeNull();
    expect(replaced.state().baseline).toBe(originalGuard.baseline);
    const queuedTwoArgDraft = replaced.setDrafts(null, { note: 'stale queued 2-arg draft' });
    expect(await queuedSaveAs).toMatchObject({ status: 'saved', revision: { id: 1, foreign: 'committed' } });
    expect(await queuedTwoArgDraft).toMatchObject({ status: 'stale-revision', current: { id: 1, foreign: 'committed' } });
    expect(replaced.state().drafts).toBeUndefined();
    expect(await replaced.setDrafts(null, { note: 'stale after foreign saveAs' }, originalGuard)).toMatchObject({
        status: 'stale-revision',
        current: { id: 1, foreign: 'committed' },
    });
});

it('rejects drafts while a foreign revision is staged and accepts them after Save As commits it, across reopen', async () => {
    const foreignPath = path.join(workDir, 'foreign-saveas.pdf');
    const failCopy = path.join(workDir, 'foreign-fail-copy.pdf');
    const okCopy = path.join(workDir, 'foreign-ok-copy.pdf');
    await writeFile(foreignPath, 'v1');

    let failMode: 'none' | 'conflict' | 'throw' = 'none';
    let pauseAfterStage: { started: PromiseWithResolvers<void>; release: PromiseWithResolvers<void> } | null = null;
    const baseStore = store();
    const customStore: IDocumentStore = {
        port: baseStore.port,
        publication: {
            witness: (dest, content) => baseStore.publication.witness(dest, content),
            source: (dest) => baseStore.publication.source(dest),
            async publish(dest, source, expected, stage, reserve) {
                if (failMode === 'conflict') {
                    await stage('staged-witness-conflict');
                    return { status: 'conflict' };
                }
                if (failMode === 'throw') {
                    throw new Error('publish failed before stage');
                }
                if (pauseAfterStage) {
                    const paused = pauseAfterStage;
                    return baseStore.publication.publish(
                        dest,
                        source,
                        expected,
                        async (witness) => {
                            await stage(witness);
                            paused.started.resolve();
                            await paused.release.promise;
                        },
                        reserve,
                    );
                }
                return baseStore.publication.publish(dest, source, expected, stage, reserve);
            },
        },
    };

    const doc = await create(customStore, { ext: 'pdf', destination: foreignPath });
    await writeFile(path.join(workDir, 'foreign-src.pdf'), 'foreign v2');
    await rename(path.join(workDir, 'foreign-src.pdf'), foreignPath);

    // Pause right after ensureCurrent(true) -> foreign: 'staged' persists across close & reopen.
    expect(await doc.materialize(true)).toMatchObject({ id: 1, witness: undefined, foreign: 'staged' });
    expect(doc.state().current?.foreign).toBe('staged');
    expect(await doc.setDrafts(1, { note: 'rejected while foreign staged' })).toMatchObject({
        status: 'stale-revision',
        current: { id: 1, foreign: 'staged' },
    });
    const docId = doc.id;
    await doc.close();

    // S5(a): Reopen with no pendingPublish preserves foreign: 'staged' and keeps rejecting drafts.
    const reopenedStaged = await open(customStore, docId);
    expect(reopenedStaged.state().current).toMatchObject({ id: 1, foreign: 'staged' });
    expect(reopenedStaged.state().current?.witness).toBeUndefined();
    expect(await reopenedStaged.setDrafts(1, { note: 'rejected after reopen while staged' })).toMatchObject({
        status: 'stale-revision',
        current: { id: 1, foreign: 'staged' },
    });

    // Failed/conflicted publish keeps foreign: 'staged' and keeps rejecting drafts.
    failMode = 'conflict';
    expect(await reopenedStaged.save({ expected: 1, saveAs: failCopy })).toEqual({ status: 'conflict' });
    expect(reopenedStaged.state().current?.foreign).toBe('staged');
    expect(await reopenedStaged.setDrafts(1, { note: 'rejected after conflict' })).toMatchObject({
        status: 'stale-revision',
        current: { id: 1, foreign: 'staged' },
    });

    failMode = 'throw';
    await expect(reopenedStaged.save({ expected: 1, saveAs: failCopy })).rejects.toThrow('publish failed before stage');
    expect(reopenedStaged.state().current?.foreign).toBe('staged');
    expect(await reopenedStaged.setDrafts(1, { note: 'rejected after failed publish' })).toMatchObject({
        status: 'stale-revision',
        current: { id: 1, foreign: 'staged' },
    });

    // Pause inside publish() AFTER record() commits staged witness + pendingPublish: foreign: 'staged' stays set.
    failMode = 'none';
    pauseAfterStage = { started: Promise.withResolvers<void>(), release: Promise.withResolvers<void>() };
    const saving = reopenedStaged.save({ expected: 1, saveAs: okCopy });
    await pauseAfterStage.started.promise;
    expect(reopenedStaged.snapshot().pendingPublish).toBeDefined();
    expect(reopenedStaged.state().current?.foreign).toBe('staged');
    const duringPending = reopenedStaged.setDrafts(1, { note: 'rejected during pendingPublish' });
    pauseAfterStage.release.resolve();
    expect(await saving).toMatchObject({ status: 'saved', revision: { id: 1, foreign: 'committed' } });
    expect(await duringPending).toMatchObject({ status: 'stale-revision', current: { id: 1, foreign: 'committed' } });
    expect(reopenedStaged.state().current?.foreign).toBe('committed');

    // Post-publication fresh draft succeeds and persists foreign: 'committed' across reopen.
    expect(await reopenedStaged.setDrafts(1, { note: 'valid post-publication draft' })).toMatchObject({
        status: 'stored',
        revision: { id: 1, foreign: 'committed' },
    });
    await reopenedStaged.close();
    const reopenedCommitted = await open(customStore, docId);
    expect(reopenedCommitted.state().current).toMatchObject({ id: 1, foreign: 'committed' });
    expect(reopenedCommitted.state().drafts).toEqual({ note: 'valid post-publication draft' });
});

it('refuses queued and later operations on a closed DocumentDirectory without touching the manifest', async () => {
    const workDir = await mkdtemp(path.join(tmpdir(), 'evb-docstore-closed-'));
    try {
        const docStore = store();
        const doc = await create(docStore, { ext: 'pdf', source: new Blob(['closed-test-v1']) });
        await doc.mutate(1, append('+v2'));
        await doc.retain([1, 2]);
        const manifestBefore = new TextDecoder().decode(await docStore.port.read(`documents/${doc.id}/manifest.json`));

        await doc.close();

        await expect(doc.ownCurrentFile()).rejects.toThrow(/is closed/u);
        await expect(doc.restore(2, 1)).rejects.toThrow(/is closed/u);
        await expect(doc.save({ expected: 2, saveAs: path.join(workDir, 'out.pdf') })).rejects.toThrow(/is closed/u);

        const manifestAfter = new TextDecoder().decode(await docStore.port.read(`documents/${doc.id}/manifest.json`));
        expect(manifestAfter).toBe(manifestBefore);
    } finally {
        await rm(workDir, { recursive: true, force: true });
    }
});

describe('save publication facts under fault injection', () => {
    it('returns saved with externalWriteCommitted=true and preserves pendingPublish when final manifest acknowledgement fails', async () => {
        const destination = '/doc/ack-fail.pdf';
        const mem = createMemoryStore();
        mem.writeDestination(destination, 'v1');
        let failAck = false;
        const port: IStorePort = {
            ...mem.port,
            writeAtomic: async (target, bytes) => {
                if (failAck && target.endsWith('manifest.json')) {
                    failAck = false;
                    throw new Error('ENOSPC: manifest acknowledgement failed');
                }
                return mem.port.writeAtomic(target, bytes);
            },
        };
        const publication: IPublicationPort = {
            ...mem.publication,
            async publish(dest, source, expected, stage, reserve) {
                const outcome = await mem.publication.publish(dest, source, expected, stage, reserve);
                failAck = true;
                return outcome;
            },
        };
        const doc = await createDocument({ port, publication }, { ext: 'pdf', destination });
        try {
            await doc.mutate(null, append('+edited'));

            const saved = await doc.save({ expected: 2 });
            const expectedWitness = await witnessOf(encode('v1+edited'));
            expect(saved).toMatchObject({
                status: 'saved',
                externalWriteCommitted: true,
                revision: { id: 2, witness: expectedWitness },
                pendingPublish: { destination, witness: expectedWitness },
            });
            expect(saved.status === 'saved' && saved.acknowledgmentError).toBeInstanceOf(Error);
            expect(mem.readDestination(destination)).toBe('v1+edited');

            const manifestOnDisk = JSON.parse(new TextDecoder().decode(await mem.port.read(`documents/${doc.id}/manifest.json`))) as {
                pendingPublish?: { destination: string; witness?: string };
            };
            expect(manifestOnDisk.pendingPublish).toEqual({ destination, witness: expectedWitness });

            // The next save settles the surviving pending witness without a false conflict and clears dirty state.
            const settled = await doc.save({ expected: 2 });
            expect(settled).toMatchObject({ status: 'saved', revision: { id: 2, witness: expectedWitness } });
            expect(settled.status === 'saved' && settled.acknowledgmentError).toBeUndefined();
            expect(doc.snapshot().pendingPublish).toBeUndefined();
            expect(doc.state().dirty).toBe(false);
        } finally {
            await doc.close();
        }
    });

    it('reports externalWriteCommitted=null and preserves pendingPublish when publish throws after staging completes', async () => {
        const destination = '/doc/unverified.pdf';
        const mem = createMemoryStore();
        mem.writeDestination(destination, 'v1');
        const publication: IPublicationPort = {
            ...mem.publication,
            async publish(_dest, source, _expected, stage, reserve) {
                const bytes = await source.file.readAt(0, source.length);
                const witness = await witnessOf(bytes);
                await reserve?.('/doc/.0123456789abcdef.tmp');
                await stage(witness);
                throw new Error('I/O failure during close: write outcome unknown');
            },
        };
        const doc = await createDocument({ port: mem.port, publication }, { ext: 'pdf', destination });
        try {
            await doc.mutate(null, append('+uncertain'));

            let caught: unknown;
            try {
                await doc.save({ expected: 2 });
            } catch (error) {
                caught = error;
            }
            const expectedWitness = await witnessOf(encode('v1+uncertain'));
            expect(caught).toBeInstanceOf(SavePublicationError);
            expect(caught).toMatchObject({
                externalWriteCommitted: null,
                pendingPublish: { destination, witness: expectedWitness },
                message: 'I/O failure during close: write outcome unknown',
            });
            expect(doc.snapshot().pendingPublish).toMatchObject({ destination, witness: expectedWitness });
        } finally {
            await doc.close();
        }
    });

    it('throws SavePublicationError(externalWriteCommitted=true) when Save As manifest acknowledgement fails before adopting the new destination', async () => {
        const original = '/doc/original.pdf';
        const copy = '/doc/copy.pdf';
        const mem = createMemoryStore();
        mem.writeDestination(original, 'v1');
        let failAck = false;
        const port: IStorePort = {
            ...mem.port,
            writeAtomic: async (target, bytes) => {
                if (failAck && target.endsWith('manifest.json')) {
                    failAck = false;
                    throw new Error('ENOSPC: Save As manifest acknowledgement failed');
                }
                return mem.port.writeAtomic(target, bytes);
            },
        };
        const publication: IPublicationPort = {
            ...mem.publication,
            async publish(dest, source, expected, stage, reserve) {
                const outcome = await mem.publication.publish(dest, source, expected, stage, reserve);
                if (dest === copy) {
                    failAck = true;
                }
                return outcome;
            },
        };
        const doc = await createDocument({ port, publication }, { ext: 'pdf', destination: original });
        try {
            await doc.mutate(null, append('+copy-edit'));

            let caught: unknown;
            try {
                await doc.save({ expected: 2, saveAs: copy });
            } catch (error) {
                caught = error;
            }
            const expectedWitness = await witnessOf(encode('v1+copy-edit'));
            expect(caught).toBeInstanceOf(SavePublicationError);
            expect(caught).toMatchObject({
                externalWriteCommitted: true,
                pendingPublish: { destination: copy, witness: expectedWitness },
                message: 'ENOSPC: Save As manifest acknowledgement failed',
            });
            expect(mem.readDestination(copy)).toBe('v1+copy-edit');
            expect(mem.readDestination(original)).toBe('v1');
            // Manifest still names `original`, so adoption was NOT reported as complete.
            expect(doc.state().destination).toBe(original);
            expect(doc.snapshot().pendingPublish).toEqual({ destination: copy, witness: expectedWitness });

            // After another edit, plain Save settles leftovers without silently switching destination to `copy.pdf`.
            await doc.mutate(2, append('+followup'));
            const plainSaved = await doc.save({ expected: 3 });
            expect(plainSaved).toMatchObject({ status: 'saved', revision: { id: 3 } });
            expect(doc.state().destination).toBe(original);
            expect(mem.readDestination(original)).toBe('v1+copy-edit+followup');
            expect(mem.readDestination(copy)).toBe('v1+copy-edit');
        } finally {
            await doc.close();
        }
    });

    it('retains conflict and keptOriginal when clearing staged pendingPublish fails after a publication conflict', async () => {
        const destination = '/doc/conflict-cleanup-fail.pdf';
        const keptOriginal = '/doc/conflict-cleanup-fail (original).pdf';
        const mem = createMemoryStore();
        mem.writeDestination(destination, 'v1');
        let failConflictCleanup = false;
        const port: IStorePort = {
            ...mem.port,
            writeAtomic: async (target, bytes) => {
                if (failConflictCleanup && target.endsWith('manifest.json')) {
                    failConflictCleanup = false;
                    throw new Error('ENOSPC: conflict cleanup manifest write failed');
                }
                return mem.port.writeAtomic(target, bytes);
            },
        };
        const publication: IPublicationPort = {
            ...mem.publication,
            async publish(_dest, source, _expected, stage) {
                const bytes = await source.file.readAt(0, source.length);
                await stage(await witnessOf(bytes));
                failConflictCleanup = true;
                return { status: 'conflict', keptOriginal };
            },
        };
        const doc = await createDocument({ port, publication }, { ext: 'pdf', destination });
        try {
            await doc.mutate(null, append('+edit'));

            const result = await doc.save({ expected: 2 });
            const expectedWitness = await witnessOf(encode('v1+edit'));
            expect(result).toMatchObject({
                status: 'conflict',
                keptOriginal,
                pendingPublish: { destination, witness: expectedWitness },
            });
            expect(result.status === 'conflict' && result.acknowledgmentError).toBeInstanceOf(Error);
            expect(doc.snapshot().pendingPublish).toEqual({ destination, witness: expectedWitness });
        } finally {
            await doc.close();
        }
    });
});

describe('interrupted publication recovery', () => {
    it('preserves the full unsettled record through a failed destination read and settles it once access returns', async () => {
        const id = 'unsettled';
        const record = {
            destination: path.join(workDir, 'previous.pdf'),
            witness: 'published',
            temp: path.join(workDir, '.previous.tmp'),
            baseline: 'original',
        };
        const manifest = { ...emptyManifest, unsettled: [record] };
        const manifestPath = await persistManifest(id, manifest);
        const witness = vi
            .fn<IPublicationPort['witness']>()
            .mockRejectedValueOnce(new Error('Transient destination I/O failure'))
            .mockResolvedValueOnce(record.witness);
        const docStore = store(createNodeStorePort(root), { ...filePublication(), witness });

        const first = await open(docStore, id);
        await first.close();
        expect(JSON.parse(await readFile(manifestPath, 'utf8'))).toEqual(manifest);
        expect(first.state().dirty).toBe(true);
        expect(witness.mock.calls).toEqual([[record.destination, false]]);

        witness.mockClear();
        const second = await open(docStore, id);
        await second.close();
        expect(witness.mock.calls).toEqual([[record.destination, false]]);
        expect(JSON.parse(await readFile(manifestPath, 'utf8'))).toEqual(emptyManifest);
        expect(second.state().dirty).toBe(false);
    });

    it.each([
        { scenario: 'rotates destination-only identity when the baseline changes', published: 'new', materialized: false, rotates: true },
        { scenario: 'keeps destination-only identity when the baseline matches', published: 'old', materialized: false, rotates: false },
        { scenario: 'keeps destination identity for materialized bytes', published: 'new', materialized: true, rotates: false },
    ])('$scenario after adopting an interrupted publication', async ({ published, materialized, rotates }) => {
        const id = 'adoption';
        const destination = path.join(workDir, 'paper.pdf');
        const shortWitness = (bytes: string) => `content-v2:${bytes.length}:${createHash('sha256').update(bytes).digest('hex')}`;
        const oldToken = 'ti1:original-identity';
        const publishedWitness = shortWitness(published);
        const current = materialized
            ? { id: 1, file: 'r1.pdf', length: published.length, witness: publishedWitness, textIdentity: 'ti1:revision-identity' }
            : undefined;
        const manifestPath = await persistManifest(id, {
            ...emptyManifest,
            current,
            destination,
            baseline: shortWitness('old'),
            destinationTextIdentity: oldToken,
            pendingPublish: { destination, witness: publishedWitness },
        });
        await writeFile(destination, published);
        if (current) {
            await writeFile(path.join(path.dirname(manifestPath), current.file), published);
        }

        const adopted = await open(store(), id);
        const persisted = JSON.parse(await readFile(manifestPath, 'utf8')) as IManifest;
        expect(persisted).toMatchObject({ baseline: publishedWitness, destination });
        expect(persisted.pendingPublish).toBeUndefined();
        if (rotates) {
            expect(persisted.destinationTextIdentity).toMatch(/^ti1:[A-Za-z0-9_-]{8,128}$/u);
            expect(persisted.destinationTextIdentity).not.toBe(oldToken);
        } else {
            expect(persisted.destinationTextIdentity).toBe(oldToken);
        }
        const expected = {
            current: current ?? null,
            baseline: publishedWitness,
            textIdentity: current?.textIdentity ?? persisted.destinationTextIdentity,
            dirty: false,
        };
        expect(adopted.state()).toMatchObject(expected);
        await adopted.close();

        const reopened = await open(store(), id);
        expect(reopened.state()).toMatchObject(expected);
        expect(JSON.parse(await readFile(manifestPath, 'utf8'))).toEqual(persisted);
    });
});

describe('revision-lineage text identity (ADR 0010)', () => {
    it('mints versioned ti1 identities, inherits only when explicitly marked, and refreshes on unclassified/imported/external writes', async () => {
        const destination = path.join(workDir, 'lineage.pdf');
        await writeFile(destination, 'v1-text');
        const doc = await create(store(), { ext: 'pdf', destination });
        const ti1 = doc.state().textIdentity;
        expect(ti1).toMatch(/^ti1:[A-Za-z0-9_-]{8,128}$/u);

        // Unchanged materialization keeps rev 1's exact textIdentity.
        await doc.materialize();
        expect(doc.state().textIdentity).toBe(ti1);

        // Proven text-preserving edit inherits the parent's textIdentity.
        await doc.mutate(1, { ...append('+bookmark'), textIdentity: 'inherit' });
        expect(doc.state().current?.id).toBe(2);
        expect(doc.state().textIdentity).toBe(ti1);

        // Unclassified write (default) refreshes textIdentity.
        await doc.mutate(2, append('+text-edit'));
        const ti3 = doc.state().textIdentity;
        expect(ti3).toMatch(/^ti1:[A-Za-z0-9_-]{8,128}$/u);
        expect(ti3).not.toBe(ti1);

        // Explicit refresh always mints a new identity.
        await doc.mutate(3, { ...append('+crop'), textIdentity: 'refresh' });
        const ti4 = doc.state().textIdentity;
        expect(ti4).not.toBe(ti3);
        expect(ti4).not.toBe(ti1);

        // Imported rewrite never inherits even if caller attempts 'inherit'.
        await doc.mutate(4, {
            kind: 'rewrite',
            source: (file) => file.writeAt(0, encode('imported-bytes')),
            imported: true,
            drafts: 'clear',
            textIdentity: 'inherit',
        });
        const ti5 = doc.state().textIdentity;
        expect(ti5).toMatch(/^ti1:[A-Za-z0-9_-]{8,128}$/u);
        expect(ti5).not.toBe(ti4);
    });

    it('falls back safely for legacy ADR 0010 manifests without textIdentity or with unknown future versions', async () => {
        const destination = path.join(workDir, 'legacy.pdf');
        await writeFile(destination, 'legacy-v1');
        const doc = await create(store(), { ext: 'pdf', destination });
        const id = doc.id;
        const manifestPath = path.join(docDir(doc), 'manifest.json');
        await doc.close();

        // Strip textIdentity fields to simulate a pre-D-5 legacy manifest on disk.
        const raw = JSON.parse(await readFile(manifestPath, 'utf8')) as Record<string, unknown>;
        delete raw.destinationTextIdentity;
        await writeFile(manifestPath, JSON.stringify(raw));

        const legacyDoc = await open(store(), id);
        expect(legacyDoc.state().textIdentity).toBeNull();

        // Even an 'inherit' mutation on a legacy parent mints a fresh ti1 identity instead of inventing inheritance.
        await legacyDoc.mutate(null, { ...append('+edit'), textIdentity: 'inherit' });
        const minted = legacyDoc.state().textIdentity;
        expect(minted).toMatch(/^ti1:/u);
        await legacyDoc.close();

        // Unknown textIdentity version string never blocks opening the manifest and falls back to null.
        const rawAfter = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            current: Record<string, unknown>;
        };
        rawAfter.current.textIdentity = 'ti99:future-format';
        await writeFile(manifestPath, JSON.stringify(rawAfter));

        const futureVersionDoc = await open(store(), id);
        expect(futureVersionDoc.state().textIdentity).toBeNull();
    });
});

describe('content-v2 witness hashed by the import copy', () => {
    const BLOCK = 64 * 1024;
    const bytesOf = (size: number) => Uint8Array.from({ length: size }, (_, index) => (index * 13 + (index >>> 10)) & 0xff);
    /** A store whose files count every witness read back from them. */
    function countingStore() {
        const readBacks: string[] = [];
        const { port } = crashingPort(
            createNodeStorePort(root),
            (operation, target) => (operation === 'witness' && readBacks.push(target), false),
            false,
        );
        return { readBacks, into: store(port) };
    }

    it.each([
        ['empty', 0],
        ['one block', BLOCK],
        ['blocks and a partial block', BLOCK * 3 + 5],
    ])('names an imported Blob (%s) by the witness its copy hashed, reading nothing back', async (_label, size) => {
        const bytes = bytesOf(size);
        const { readBacks, into } = countingStore();
        const doc = await create(into, { ext: 'pdf', source: new Blob([bytes]), imported: true });
        expect(doc.state().current).toMatchObject({ length: size, witness: await witnessOf(bytes) });
        expect(doc.snapshot().baseline).toBe(await witnessOf(bytes));
        expect(readBacks).toEqual([]);
        expect(new Uint8Array(await readFile(path.join(docDir(doc), 'r1.pdf')))).toEqual(bytes);
    });

    it('reads a cloned import back once, since a clone passes no bytes to hash', async () => {
        const bytes = bytesOf(BLOCK + 1);
        const source = path.join(workDir, 'picked.pdf');
        await writeFile(source, bytes);
        const { readBacks, into } = countingStore();
        const doc = await create(into, { ext: 'pdf', source, imported: true });
        expect(doc.state().current?.witness).toBe(await witnessOf(bytes));
        expect(readBacks).toEqual([expect.stringMatching(/\/r1\.pdf$/u)]);
    });

    it('fails the import with the abort that stopped its copy and keeps no revision file', async () => {
        const abort = new DOMException('The import was canceled', 'AbortError');
        const failing = new Blob([bytesOf(BLOCK * 2)]);
        failing.stream = () =>
            new ReadableStream<Uint8Array<ArrayBuffer>>({
                pull(controller) {
                    controller.enqueue(bytesOf(BLOCK + 3));
                    controller.error(abort);
                },
            });
        await expect(createDocument(store(), { ext: 'pdf', source: failing, imported: true })).rejects.toBe(abort);
        const left = await readdir(root, { recursive: true }).catch(() => []);
        expect(left.filter((name) => name.endsWith('.pdf'))).toEqual([]);
    });

    it.each([
        ['the published bytes', true],
        ['bytes of the same size another program wrote', false],
    ])('settles a crashed Save of an import by reading the destination back: %s', async (_label, intact) => {
        const bytes = bytesOf(BLOCK * 2 + 9);
        const destination = path.join(workDir, 'saved.pdf');
        let published = false;
        const crash = crashingPort(
            createNodeStorePort(root),
            (operation, target) => published && operation === 'writeAtomic' && target.endsWith('manifest.json'),
        );
        // Stages the revision's own witness, as browser publication does, instead of hashing the bytes again.
        const publication: IPublicationPort = {
            ...filePublication(),
            async publish(_destination, source, _expected, stage) {
                await stage(source.witness!);
                await writeFile(destination, await source.file.readAt(0, source.length));
                published = true;
                return { status: 'published', witness: source.witness! };
            },
        };
        const doc = await createDocument(store(crash.port, publication), { ext: 'pdf', source: new Blob([bytes]), imported: true });
        const imported = doc.state().current!.witness!;
        expect(imported).toBe(await witnessOf(bytes));
        await expect(doc.save({ expected: 1, saveAs: destination })).rejects.toMatchObject({
            externalWriteCommitted: true,
            pendingPublish: { destination, witness: imported },
        });
        await crash.kill();
        if (!intact) {
            await writeFile(destination, bytesOf(bytes.byteLength).reverse());
        }

        const reopened = await open(store(), doc.id);
        expect(reopened.snapshot().pendingPublish).toBeUndefined();
        // Adopted only when the bytes read back from the destination carry the witness the copy hashed.
        expect(reopened.snapshot().destination ?? null).toBe(intact ? destination : null);
        expect(reopened.snapshot().baseline).toBe(imported);
    });
});

describe('copyNewFile exclusive staging', () => {
    let dir = '';

    beforeEach(async () => {
        dir = await mkdtemp(path.join(tmpdir(), 'evb-copy-new-file-'));
    });

    afterEach(async () => {
        vi.restoreAllMocks();
        await rm(dir, { recursive: true, force: true });
    });

    it.each(['file', 'directory', 'symlink-to-directory'] as const)(
        'rejects existing %s targets without overwriting or writing inside them',
        async (competitorKind) => {
            if (competitorKind === 'symlink-to-directory' && process.platform === 'win32') {
                return;
            }
            const source = path.join(dir, 'source.pdf');
            const target = path.join(dir, 'target.pdf');
            const symlinkDestDir = path.join(dir, 'symlink-dest');
            await writeFile(source, 'source-bytes', 'utf8');
            if (competitorKind === 'file') {
                await writeFile(target, 'competitor-bytes', 'utf8');
            } else if (competitorKind === 'directory') {
                await mkdir(target);
            } else {
                await mkdir(symlinkDestDir);
                await symlink(symlinkDestDir, target);
            }

            await expect(copyNewFile(source, target)).rejects.toMatchObject(
                process.platform === 'win32' && competitorKind === 'directory'
                    ? { code: expect.stringMatching(/^(?:EEXIST|EPERM)$/u) }
                    : { code: 'EEXIST' },
            );

            if (competitorKind === 'file') {
                expect(await readFile(target, 'utf8')).toBe('competitor-bytes');
            } else if (competitorKind === 'directory') {
                expect((await promises.lstat(target)).isDirectory()).toBe(true);
                expect(await readdir(target)).toEqual([]);
            } else {
                expect((await promises.lstat(target)).isSymbolicLink()).toBe(true);
                expect(await readdir(symlinkDestDir)).toEqual([]);
            }
        },
    );

    it.skipIf(process.platform !== 'darwin').each(['file', 'directory', 'symlink-to-directory'] as const)(
        'rejects with EEXIST without writing through or deleting a competing %s inserted after macOS lstat',
        async (competitorKind) => {
            const source = path.join(dir, 'source.pdf');
            const target = path.join(dir, 'target.pdf');
            const symlinkDestDir = path.join(dir, 'symlink-dest');
            await writeFile(source, 'source-bytes', 'utf8');
            if (competitorKind === 'symlink-to-directory') {
                await mkdir(symlinkDestDir);
            }

            const realLstat = promises.lstat.bind(promises);
            let inserted = false;
            vi.spyOn(promises, 'lstat').mockImplementation(async (candidate, options) => {
                if (!inserted && String(candidate) === target) {
                    inserted = true;
                    try {
                        return await realLstat(candidate, options);
                    } catch (error) {
                        if (competitorKind === 'file') {
                            await writeFile(target, 'competitor-bytes', 'utf8');
                        } else if (competitorKind === 'directory') {
                            await mkdir(target);
                        } else {
                            await symlink(symlinkDestDir, target);
                        }
                        throw error;
                    }
                }
                return realLstat(candidate, options);
            });

            await expect(copyNewFile(source, target)).rejects.toMatchObject(
                process.platform === 'win32' && competitorKind === 'directory'
                    ? { code: expect.stringMatching(/^(?:EEXIST|EPERM)$/u) }
                    : { code: 'EEXIST' },
            );

            if (competitorKind === 'file') {
                expect(await readFile(target, 'utf8')).toBe('competitor-bytes');
            } else if (competitorKind === 'directory') {
                expect((await realLstat(target)).isDirectory()).toBe(true);
                expect(await readdir(target)).toEqual([]);
            } else {
                expect((await realLstat(target)).isSymbolicLink()).toBe(true);
                expect(await readdir(symlinkDestDir)).toEqual([]);
            }
            // Private staging directories must be cleaned up on failure.
            expect((await readdir(dir)).filter((entry) => entry.startsWith('.evb-clone-'))).toEqual([]);
        },
    );

    it('copyNewWorkingFile makes read-only copies owner-writable without altering the source, its aliases, or ordinary modes', async () => {
        const roSource = path.join(dir, 'readonly.pdf');
        const roAlias = path.join(dir, 'readonly-alias.pdf');
        const roTarget = path.join(dir, 'working-ro.pdf');
        const rwSource = path.join(dir, 'writable.pdf');
        const rwTarget = path.join(dir, 'working-rw.pdf');
        await writeFile(roSource, 'readonly-bytes', 'utf8');
        await link(roSource, roAlias);
        await chmod(roSource, 0o444);
        await writeFile(rwSource, 'writable-bytes', 'utf8');
        if (process.platform !== 'win32') {
            await chmod(rwSource, 0o644);
        }
        try {
            await copyNewWorkingFile(roSource, roTarget);
            expect(await readFile(roTarget, 'utf8')).toBe('readonly-bytes');
            const handle = await openFile(roTarget, 'r+');
            await handle.close();
            if (process.platform !== 'win32') {
                const [srcStat, aliasStat, dstStat] = await Promise.all([stat(roSource), stat(roAlias), stat(roTarget)]);
                expect(dstStat.ino).not.toBe(srcStat.ino);
                expect(dstStat.mode & 0o777).toBe(0o600);
                expect(srcStat.mode & 0o777).toBe(0o444);
                expect(aliasStat.mode & 0o777).toBe(0o444);
            }

            await copyNewWorkingFile(rwSource, rwTarget);
            expect(await readFile(rwTarget, 'utf8')).toBe('writable-bytes');
            if (process.platform !== 'win32') {
                expect((await stat(rwTarget)).mode & 0o777).toBe(0o644);
            }
        } finally {
            await chmod(roSource, 0o600).catch(() => undefined);
        }
    });

    it('copyNewWorkingFile rejects an existing target with EEXIST without modifying or removing either file', async () => {
        const source = path.join(dir, 'source.pdf');
        const target = path.join(dir, 'existing.pdf');
        await writeFile(source, 'source-bytes', 'utf8');
        await chmod(source, 0o444);
        await writeFile(target, 'existing-bytes', 'utf8');
        try {
            await expect(copyNewWorkingFile(source, target)).rejects.toMatchObject({ code: 'EEXIST' });
            expect(await readFile(source, 'utf8')).toBe('source-bytes');
            expect(await readFile(target, 'utf8')).toBe('existing-bytes');
        } finally {
            await chmod(source, 0o600).catch(() => undefined);
        }
    });

    it('port.move detaches a read-only staged file so surviving hard-link aliases remain read-only while the store copy is writable', async () => {
        const storeDir = path.join(dir, 'store');
        const port = createNodeStorePort(storeDir);
        const staged = path.join(dir, 'staged.pdf');
        const alias = path.join(dir, 'alias.pdf');
        await writeFile(staged, 'staged-bytes', 'utf8');
        await link(staged, alias);
        await chmod(staged, 0o444);
        try {
            await port.move!(staged, 'docs/d1/r1.pdf');
            await expect(stat(staged)).rejects.toMatchObject({ code: 'ENOENT' });
            const moved = path.join(storeDir, 'docs', 'd1', 'r1.pdf');
            expect(await readFile(moved, 'utf8')).toBe('staged-bytes');
            const handle = await openFile(moved, 'r+');
            await handle.close();
            if (process.platform !== 'win32') {
                const [aliasStat, movedStat] = await Promise.all([stat(alias), stat(moved)]);
                expect(movedStat.ino).not.toBe(aliasStat.ino);
                expect(movedStat.mode & 0o777).toBe(0o600);
                expect(aliasStat.mode & 0o777).toBe(0o444);
            }
            expect(await readFile(alias, 'utf8')).toBe('staged-bytes');
        } finally {
            await chmod(alias, 0o600).catch(() => undefined);
        }
    });

    it('writeAtomic retries transient Windows rename locks and preserves the primary error if temp cleanup fails', async () => {
        const storeDir = path.join(dir, 'win-store');
        const sleeps: number[] = [];
        const port = createNodeStorePort(storeDir, {
            windowsRetry: {
                platform: 'win32',
                sleep: async (ms) => {
                    sleeps.push(ms);
                },
            },
        });
        const realRename = promises.rename.bind(promises);
        const renameSpy = vi
            .spyOn(promises, 'rename')
            .mockRejectedValueOnce(Object.assign(new Error('transient EBUSY'), { code: 'EBUSY' }))
            .mockRejectedValueOnce(Object.assign(new Error('transient EACCES'), { code: 'EACCES' }))
            .mockImplementationOnce(realRename);

        try {
            await port.writeAtomic('docs/d1/manifest.json', encode('{"ok":true}'));
            expect(sleeps).toEqual([10, 25]);
            expect(await readFile(path.join(storeDir, 'docs', 'd1', 'manifest.json'), 'utf8')).toBe('{"ok":true}');

            // Exhaust retries and also fail temp cleanup: the primary rename error must be preserved.
            sleeps.length = 0;
            const primaryError = Object.assign(new Error('rename blocked'), { code: 'EPERM' });
            renameSpy.mockRejectedValue(primaryError);
            const rmSpy = vi.spyOn(promises, 'rm').mockRejectedValueOnce(Object.assign(new Error('cleanup failed'), { code: 'EBUSY' }));

            await expect(port.writeAtomic('docs/d1/manifest.json', encode('{"ok":false}'))).rejects.toBe(primaryError);
            expect(sleeps).toEqual([10, 25, 50, 100, 200]);
            expect(rmSpy).toHaveBeenCalledTimes(1);
        } finally {
            vi.restoreAllMocks();
        }
    });
});
