import { EventEmitter } from 'node:events';
import { existsSync, renameSync, utimesSync, writeFileSync } from 'node:fs';
import * as fsPromises from 'node:fs/promises';
import {
    appendFile,
    chmod,
    copyFile,
    link,
    mkdtemp,
    readFile,
    readdir,
    rename,
    rm,
    stat,
    symlink,
    utimes,
    writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { requirePaneId } from '@contracts/editorPanes';
import { requireEpochMs } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';
import type { IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

const diagnosticLog = vi.hoisted(() => ({ warn: vi.fn(), error: vi.fn(), info: vi.fn(), debug: vi.fn() }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => diagnosticLog }));

let tempRoot = '';
const originalAppStateDir = process.env.EVB_APP_STATE_DIR;

/**
 * FAT32 under Windows numbers a file by where its directory entry lies: a rename gives the same file a new id and
 * keeps its size, time and volume (#353). While `dir` is set, files directly in it report such an id, by path and
 * through a handle opened at that path.
 */
const fat32 = vi.hoisted(() => ({
    dir: '',
    names: new Map<string, bigint>(),
    afterCheck: undefined as undefined | (() => void),
    renumber: <T>(_path: unknown, stats: T) => stats,
}));

/** Runs around each look at a file's metadata, by path or through a handle opened at that path. */
const fileChecks = vi.hoisted(() => ({
    before: undefined as undefined | ((path: unknown) => Promise<void>),
    after: undefined as undefined | ((path: unknown) => Promise<void>),
}));

vi.mock('node:fs/promises', async (importOriginal) => {
    const original = await importOriginal<typeof fsPromises>();
    const checked = async <T>(path: unknown, look: () => Promise<T>) => {
        await fileChecks.before?.(path);
        const stats = await look();
        await fileChecks.after?.(path);
        return stats;
    };
    const open = (async (path, flags, mode) => {
        const handle = await original.open(path, flags, mode);
        const stat = handle.stat.bind(handle);
        handle.stat = (async (options?: { bigint?: boolean }) =>
            checked(path, async () => fat32.renumber(path, await stat(options)))) as typeof handle.stat;
        return handle;
    }) as typeof original.open;
    const stat = ((path, options) => checked(path, () => original.stat(path, options))) as typeof original.stat;
    return { ...original, open: vi.fn(open), stat };
});

vi.mock('node:fs', async (importOriginal) => {
    const original = await importOriginal<typeof import('node:fs')>();
    const { basename: nameOf, dirname: folderOf } = await import('node:path');
    fat32.renumber = (path, stats) => {
        const ino = (stats as { ino?: unknown } | undefined)?.ino;
        if (!fat32.dir || typeof path !== 'string' || folderOf(path) !== fat32.dir || typeof ino !== 'bigint') {
            return stats;
        }
        const name = nameOf(path);
        if (!fat32.names.has(name)) {
            fat32.names.set(name, BigInt(fat32.names.size + 1));
        }
        (stats as { ino: bigint }).ino = (ino << 16n) + fat32.names.get(name)!;
        return stats;
    };
    const statSync = ((path: string, options?: { bigint?: boolean }) => {
        const stats = fat32.renumber(path, original.statSync(path, options));
        // A Save's check is the first look at the PDF while its staged copy lies beside it.
        if (
            fat32.afterCheck &&
            typeof path === 'string' &&
            folderOf(path) === fat32.dir &&
            nameOf(path) === 'report.pdf' &&
            original.readdirSync(fat32.dir).some((entry) => /^\.[0-9a-f]{16}\.tmp$/u.test(entry))
        ) {
            const act = fat32.afterCheck;
            fat32.afterCheck = undefined;
            act();
        }
        return stats;
    }) as typeof original.statSync;
    return { ...original, statSync };
});

vi.mock('electron', () => ({
    app: { getPath: vi.fn(() => tempRoot) },
    webContents: { fromId: vi.fn(() => undefined) },
}));
vi.mock('@electron/features/scan-cleanup/public/generatedOutputs', () => ({
    touchScanCleanupGeneratedOutput: vi.fn(async () => undefined),
}));

const store = await import('@electron/file-access/documentStore');
const { SavePublicationError } = await import('@document-store/documentDirectory');
const { createNodeStorePort } = await import('@document-store/nodeStorePort');
const { createDesktopPublication } = await import('@electron/file-access/documentPublication');
const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
const { explainWriteRefusal } = await import('@electron/file-access/explainWriteRefusal');
const checkpoints = await import('@electron/workspaceCheckpointStore');
const { findKeptOriginal } = await import('@electron/file-access/keptOriginalNotices');
const { cancelMainOperationsForOwner, registerMainOperation } = await import('@electron/operation-lifecycle/mainOperationLifecycle');
const { allowOpenPath, allowOpenPathForOwnerId, requireOpenPath } = await import('@electron/file-access/openPathCapabilities');
const { handleFileReadRange, withContentReadLease } = await import('@electron/features/documents/main/documentFileReadHandlers');
const { handleNativePdfMutationsApplyToWorkingCopy } = await import('@electron/features/documents/main/nativePdfMutationSaveHandlers');
const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
const { markUnprovenNativeTermination } = await import('@contracts/nativeErrors');
const { normalizePdfNativeMutationSet } = await import('@contracts/nativePdfMutations');
const { clearWorkingCopyQuarantinesForTests } = await import('@electron/file-access/workingCopyQuarantine');
const { resolveNativeProcessSupervisorPath } = await import('@electron/native-tools/resolveNativeToolsBase');
const { isAllowedReadPath, isAllowedWritePath, resetPathValidatorCachesForTests, resolveAllowedReadPath, resolveAllowedWritePath } =
    await import('@electron/utils/pathValidator');

const ORIGINAL = new TextEncoder().encode('%PDF-1.7\noriginal bytes\n%%EOF\n');
const EDITED = new TextEncoder().encode('%PDF-1.7\nedited bytes\n%%EOF\n');
/** Other bytes of `ORIGINAL`'s length, such as another program's edit. */
const SAME_SIZE_OTHER = new TextEncoder().encode('%PDF-1.7\nORIGINAL BYTES\n%%EOF\n');

let pdfFixtures = '';
let editedFixture = '';

beforeAll(async () => {
    pdfFixtures = await mkdtemp(join(tmpdir(), 'evb-document-store-fixtures-'));
    editedFixture = join(pdfFixtures, 'edited.pdf');
    await Promise.all([writeFile(join(pdfFixtures, 'report.pdf'), ORIGINAL), writeFile(editedFixture, EDITED)]);
});

afterAll(async () => {
    if (pdfFixtures) {
        await rm(pdfFixtures, { recursive: true, force: true });
    }
});

async function writeTemp(name: string, bytes: Uint8Array) {
    const path = join(tempRoot, name);
    await writeFile(path, bytes);
    return path;
}

async function openPdf(owner = 7) {
    const pdf = join(tempRoot, 'report.pdf');
    await copyFile(join(pdfFixtures, 'report.pdf'), pdf);
    const entry = await store.openDocumentFromFile(pdf, { ownerWebContentsId: owner });
    return { pdf, entry };
}

async function readAll(entry: Awaited<ReturnType<typeof store.openDocumentFromFile>>) {
    return store.readOpenDocument(entry, 0, store.statOpenDocument(entry).size);
}

/** A restart: the store's registry is gone, the disk stays. */
function restart() {
    return store.setDocumentStoreRootForTests(join(tempRoot, 'store'));
}

const displaced = (pdf: string) => join(dirname(pdf), `.${basename(pdf)}.evb-replaced`);

function gate() {
    let resolve!: () => void;
    const promise = new Promise<void>((done) => {
        resolve = done;
    });
    return { promise, resolve };
}

/** Leaves the document as a crash during its Save's publish would: the witness about to be published is recorded. */
/**
 * A Save that crashed after staging its publish: the edits are committed and the copy that would replace the PDF lies
 * beside it, its metadata staged as `pendingPublish`, as Save stages it. Returns that copy, which a test renames over
 * the PDF to model a replace that finished.
 */
async function crashDuringPublish(entry: Awaited<ReturnType<typeof store.openDocumentFromFile>>, edited: string) {
    await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: edited }, 'write');
    const { doc } = entry;
    const destination = doc.state().destination!;
    const copy = join(dirname(destination), '.0123456789abcdef.tmp');
    await writeFile(copy, await readAll(entry));
    const witness = (await doc.store.publication.witness(copy))!;
    await doc.run(async () => {
        const current = (await doc.ensureCurrent())!;
        await doc.commit({ ...doc.snapshot(), current: { ...current, witness }, pendingPublish: { destination, witness, temp: copy } });
    });
    return copy;
}

beforeEach(async () => {
    vi.clearAllMocks();
    tempRoot = await mkdtemp(join(tmpdir(), 'evb-document-store-'));
    await store.setDocumentStoreRootForTests(join(tempRoot, 'store'));
});

afterEach(async () => {
    vi.restoreAllMocks();
    fileChecks.before = undefined;
    fileChecks.after = undefined;
    if (originalAppStateDir === undefined) {
        delete process.env.EVB_APP_STATE_DIR;
    } else {
        process.env.EVB_APP_STATE_DIR = originalAppStateDir;
    }
    clearWorkingCopyQuarantinesForTests();
    await store.setDocumentStoreRootForTests(null);
    await rm(tempRoot, { recursive: true, force: true });
});

describe('desktop document store', () => {
    it('removes the copy a crashed Save staged beside the PDF, which its record names, and nothing else there', async () => {
        const { pdf, entry } = await openPdf();
        await store.commitDocumentMutation(entry, '1' as never, { kind: 'rewrite', source: editedFixture }, 'write');
        const staged = join(dirname(pdf), '.0123456789abcdef.tmp');
        const unnamed = join(dirname(pdf), '.fedcba9876543210.tmp');
        await Promise.all([copyFile(editedFixture, staged), copyFile(editedFixture, unnamed)]);
        const { doc } = entry;
        await doc.run(() => doc.commit({ ...doc.snapshot(), pendingPublish: { destination: pdf, temp: staged } }));
        const id = doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
        expect(existsSync(staged)).toBe(false);
        expect(existsSync(unnamed)).toBe(true);
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        expect(reopened.doc.snapshot().pendingPublish).toBeUndefined();
    });

    describe.runIf(process.platform !== 'win32')('an open PDF that leaves its original path', () => {
        it('serves the opened bytes, retains revision 1 on demand and refuses Save to the missing path', async () => {
            const { pdf, entry } = await openPdf();
            await rm(pdf);
            expect(await readAll(entry)).toEqual(ORIGINAL);
            expect(entry.doc.state()).toMatchObject({ current: null, dirty: false });

            const opened = await Promise.all([1, 2].map(() => store.runWithWorkingCopyReadBacking(entry.ref, (path) => readFile(path))));
            expect(opened).toEqual([Buffer.from(ORIGINAL), Buffer.from(ORIGINAL)]);
            expect(entry.doc.state()).toMatchObject({ current: { id: 1 }, dirty: false });
            expect(store.documentRevisionToken(entry)).toBe('1');

            await store.commitDocumentMutation(entry, '1' as never, { kind: 'rewrite', source: editedFixture }, 'write');
            const revision = store.documentRevisionToken(entry);
            expect(await store.saveOpenDocument(entry, revision)).toMatchObject({ status: 'conflict' });
            expect(existsSync(pdf)).toBe(false);
            const saved = join(tempRoot, 'rescued.pdf');
            expect(await store.saveOpenDocument(entry, revision, { saveAs: saved })).toMatchObject({ status: 'saved' });
            expect(await readFile(saved)).toEqual(Buffer.from(EDITED));
        });

        it('can Save As before another page is read, even when the original has moved', async () => {
            const { pdf, entry } = await openPdf();
            const moved = join(tempRoot, 'moved.pdf');
            await rename(pdf, moved);
            const saved = join(tempRoot, 'saved.pdf');
            expect(await store.saveOpenDocument(entry, '1' as never, { saveAs: saved })).toMatchObject({ status: 'saved' });
            expect(await readFile(saved)).toEqual(Buffer.from(ORIGINAL));
            expect(await readFile(moved)).toEqual(Buffer.from(ORIGINAL));
            expect(existsSync(pdf)).toBe(false);
        });

        it('refuses the held file if its bytes changed after it moved', async () => {
            const { pdf, entry } = await openPdf();
            const moved = join(tempRoot, 'moved.pdf');
            await rename(pdf, moved);
            await appendFile(moved, EDITED);
            expect(() => store.statOpenDocument(entry)).toThrow('original document changed');
            await expect(store.requireDocumentFile(entry)).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
            expect(entry.doc.state().current).toBeNull();
        });
    });

    it('keeps an edit in the working copy and leaves the PDF alone until Save', async () => {
        const { pdf, entry } = await openPdf();

        const event = await store.commitDocumentMutation(entry, '1' as never, { kind: 'rewrite', source: editedFixture }, 'write');

        expect(event.token).not.toBe(event.previousToken);
        expect(await readAll(entry)).toEqual(EDITED);
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        expect(entry.doc.state().dirty).toBe(true);
    });

    it.runIf(process.platform !== 'win32' && resolveNativeProcessSupervisorPath(import.meta.dirname) !== null)(
        'keeps the PDF at its path throughout a Save on a volume that can exchange',
        async () => {
            const { pdf, entry } = await openPdf();
            const edited = await writeTemp('edited.pdf', EDITED);
            let missing = 0;
            let watching = true;
            const watch = () => {
                if (!existsSync(pdf)) {
                    missing += 1;
                }
                if (watching) {
                    setImmediate(watch);
                }
            };
            watch();
            try {
                expect(await store.saveOpenDocument(entry, '1' as never, { commit: { kind: 'rewrite', source: edited } })).toMatchObject({
                    status: 'saved',
                });
            } finally {
                watching = false;
            }

            expect(missing).toBe(0);
            expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
            expect((await readdir(dirname(pdf))).filter((name) => name.startsWith('.') || name.includes('report'))).toEqual(['report.pdf']);
        },
    );

    it('saves by committing, checking, publishing and acknowledging, leaving nothing beside the PDF', async () => {
        const { pdf, entry } = await openPdf();
        const edited = await writeTemp('edited.pdf', EDITED);

        const result = await store.saveOpenDocument(entry, '1' as never, { commit: { kind: 'rewrite', source: edited } });

        expect(result).toMatchObject({ status: 'saved' });
        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(entry.doc.state()).toMatchObject({ dirty: false, destination: pdf });
        expect((await readdir(dirname(pdf))).filter((name) => name.includes('report'))).toEqual(['report.pdf']);
    });

    it('announces the committed Save revision before a page read can go stale during publication', async () => {
        const { pdf, entry } = await openPdf();
        const previous = store.documentRevisionToken(entry);
        await store.setOpenDocumentDrafts(entry, previous, { annotationRecovery: {} });
        await appendFile(await store.prepareDocumentAppend(entry), EDITED);
        const events: string[] = [];
        const stop = store.onDocumentRevisionChanged((event) => events.push(event.token));
        const { publication } = entry.doc.store;
        const publish = publication.publish.bind(publication);
        let atPublish: string[] | undefined;
        vi.spyOn(publication, 'publish').mockImplementationOnce(async (...args) => {
            expect(() => store.assertWorkingCopyRevisionCurrent(entry.ref, previous, 7)).toThrow(
                expect.objectContaining({ code: 'STALE_REVISION' }),
            );
            atPublish = [...events];
            return publish(...args);
        });
        try {
            expect(await store.saveOpenDocument(entry, previous, { commit: { kind: 'extend' } })).toMatchObject({ status: 'saved' });
        } finally {
            stop();
        }
        expect(atPublish).toEqual([store.documentRevisionToken(entry)]);
        expect(events).toEqual(atPublish);
        expect(await readFile(pdf)).toEqual(Buffer.concat([ORIGINAL, EDITED]));
    });

    it('refuses a Save when the PDF changed elsewhere, keeping both the outside bytes and the work', async () => {
        const { pdf, entry } = await openPdf();
        const edited = await writeTemp('edited.pdf', EDITED);
        await store.commitDocumentMutation(entry, '1' as never, { kind: 'rewrite', source: edited }, 'write');
        const outside = new TextEncoder().encode('%PDF-1.7\nchanged by another program\n%%EOF\n');
        await writeFile(pdf, outside);

        const result = await store.saveOpenDocument(entry, store.documentRevisionToken(entry));

        expect(result).toEqual({ status: 'conflict' });
        expect(await readFile(pdf)).toEqual(Buffer.from(outside));
        expect(await readAll(entry)).toEqual(EDITED);
        expect(existsSync(displaced(pdf))).toBe(false);
    });

    it('refuses a Save when another program put a file of the same size and modification time in place of the PDF', async () => {
        const pdf = await writeTemp('report.pdf', ORIGINAL);
        await utimes(pdf, 1_700_000_000, 1_700_000_000);
        const entry = await store.openDocumentFromFile(pdf, { ownerWebContentsId: 7 });
        await store.commitDocumentMutation(
            entry,
            '1' as never,
            { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) },
            'write',
        );
        const foreign = new TextEncoder().encode('%PDF-1.7\nforeign! bytes\n%%EOF\n');
        const replacement = await writeTemp('replacement.pdf', foreign);
        await utimes(replacement, 1_700_000_000, 1_700_000_000);
        const before = await stat(pdf, { bigint: true });
        await rename(replacement, pdf);
        const after = await stat(pdf, { bigint: true });
        expect([after.size, after.mtimeNs]).toEqual([before.size, before.mtimeNs]);

        expect(await store.saveOpenDocument(entry, store.documentRevisionToken(entry))).toEqual({ status: 'conflict' });
        expect(await readFile(pdf)).toEqual(Buffer.from(foreign));
        expect(await readAll(entry)).toEqual(EDITED);
    });

    it('commits the edits a refused Save carried and tells every window, so Save As publishes them elsewhere', async () => {
        const { pdf, entry } = await openPdf();
        const edited = await writeTemp('edited.pdf', EDITED);
        // Unsaved annotations give the document its own copy of the PDF as the person saw it.
        await store.setOpenDocumentDrafts(entry, '1', { annotationRecovery: {} });
        await writeFile(pdf, new TextEncoder().encode('%PDF-1.7\nchanged elsewhere\n%%EOF\n'));
        const events: string[] = [];
        const stop = store.onDocumentRevisionChanged((event) => events.push(event.token));

        expect(await store.saveOpenDocument(entry, '1' as never, { commit: { kind: 'rewrite', source: edited } })).toEqual({
            status: 'conflict',
        });
        stop();
        const committed = store.documentRevisionToken(entry);
        expect(events).toEqual([committed]);
        expect(entry.doc.state()).toMatchObject({ dirty: true, drafts: undefined });
        const elsewhere = join(tempRoot, 'elsewhere.pdf');
        expect(await store.saveOpenDocument(entry, committed, { saveAs: elsewhere })).toMatchObject({ status: 'saved' });
        expect(await readFile(elsewhere)).toEqual(Buffer.from(EDITED));
    });

    it.each([false, true])('undoes to the PDF as opened after a Save and a restart (Save As: %s)', async (saveAs) => {
        const { pdf, entry } = await openPdf();
        await store.rewriteDocument(entry, async (_input, output) => writeFile(output, EDITED), 'page-ops');
        await store.retainOpenDocumentRevisions(entry, ['1' as never]);
        const copy = join(tempRoot, 'copy.pdf');
        expect(await store.saveOpenDocument(entry, store.documentRevisionToken(entry), saveAs ? { saveAs: copy } : {})).toMatchObject({
            status: 'saved',
        });
        expect(await readFile(saveAs ? copy : pdf)).toEqual(Buffer.from(EDITED));
        const id = entry.doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
        await store.restoreOpenDocumentRevision(reopened, '1' as never, store.documentRevisionToken(reopened));
        expect(await readAll(reopened)).toEqual(ORIGINAL);
    });

    it('refuses a Save as a stale revision without writing anything', async () => {
        const { pdf, entry } = await openPdf();
        const edited = await writeTemp('edited.pdf', EDITED);
        await store.commitDocumentMutation(entry, '1' as never, { kind: 'rewrite', source: edited }, 'write');

        expect(await store.saveOpenDocument(entry, '1' as never)).toMatchObject({ status: 'stale-revision' });
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
    });

    it.each(['before install', 'after install'] as const)('keeps the original after Save fails %s and the user discards', async (phase) => {
        const { pdf, entry } = await openPdf();
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedFixture }, 'write');
        const publication = entry.doc.store.publication;
        const real = { ...publication };
        Object.assign(
            publication,
            createDesktopPublication((name) => join(tempRoot, 'store', name), {
                windowsRetry: { platform: 'win32', delaysMs: [] },
            }),
        );
        const error = Object.assign(new Error('injected replacement failure'), { code: 'EIO' });
        let injected = false;
        const originalOpen = vi.mocked(fsPromises.open).getMockImplementation()!;
        const originalUnlink = fsPromises.unlink;
        vi.mocked(fsPromises.open).mockImplementation(async (path, flags, mode) => {
            const handle = await originalOpen(path, flags, mode);
            if (!injected && phase === 'before install' && path === displaced(pdf)) {
                handle.sync = async () => {
                    injected = true;
                    throw error;
                };
            }
            return handle;
        });
        const unlink = vi.spyOn(fsPromises, 'unlink').mockImplementation(async (path) => {
            if (
                !injected &&
                phase === 'after install' &&
                typeof path === 'string' &&
                /^\.[0-9a-f]{16}\.tmp$/u.test(basename(path)) &&
                dirname(path) === tempRoot &&
                existsSync(displaced(pdf))
            ) {
                injected = true;
                throw error;
            }
            return originalUnlink(path);
        });
        try {
            await expect(store.saveOpenDocument(entry, store.documentRevisionToken(entry))).rejects.toMatchObject({ cause: error });
            expect(injected).toBe(true);
            await expect(store.discardOpenDocument(entry)).resolves.toBe(true);
            await restart();
            expect(await readFile(pdf)).toEqual(Buffer.from(phase === 'before install' ? ORIGINAL : EDITED));
            if (phase === 'after install') {
                expect(await readFile(join(dirname(pdf), 'report (original).pdf'))).toEqual(Buffer.from(ORIGINAL));
            }
            expect(existsSync(displaced(pdf))).toBe(false);
        } finally {
            unlink.mockRestore();
            vi.mocked(fsPromises.open).mockImplementation(originalOpen);
            Object.assign(publication, real);
        }
    });

    it.each(['staged', 'displaced', 'installed', 'exchanged'] as const)(
        'discard after an interrupted save preserves original bytes (%s)',
        async (phase) => {
            const { pdf, entry } = await openPdf();
            const copy = await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
            if (phase === 'displaced' || phase === 'installed') {
                await rename(pdf, displaced(pdf));
                if (phase === 'installed') {
                    await rename(copy, pdf);
                }
            } else if (phase === 'exchanged') {
                const aside = join(tempRoot, 'exchanging');
                await rename(pdf, aside);
                await rename(copy, pdf);
                await rename(aside, copy);
            }

            await expect(store.discardOpenDocument(entry)).resolves.toBe(true);
            await restart();

            const installed = phase === 'installed' || phase === 'exchanged';
            expect(await readFile(pdf)).toEqual(Buffer.from(installed ? EDITED : ORIGINAL));
            if (installed) {
                expect(await readFile(join(tempRoot, 'report (original).pdf'))).toEqual(Buffer.from(ORIGINAL));
            }
            expect(existsSync(displaced(pdf))).toBe(false);
            expect(existsSync(copy)).toBe(false);
        },
    );

    it('keeps the interrupted publication journal while the destination is inaccessible', async () => {
        const { pdf, entry } = await openPdf();
        await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        const manifest = entry.doc.path('manifest.json');
        const refuse = () => Promise.reject(new Error('destination unavailable'));
        entry.doc.store.publication.settle = refuse;
        await expect(store.discardOpenDocument(entry)).resolves.toBe(true);
        expect(existsSync(join(tempRoot, 'store', manifest))).toBe(true);
        await restart();
        store.getDocumentStore().publication.settle = refuse;
        expect.soft(await store.unheldUnsavedDocuments()).not.toContain(entry.doc.id);
        await store.collectStaleDocuments();
        expect(existsSync(join(tempRoot, 'store', manifest))).toBe(true);
        expect(await readFile(displaced(pdf))).toEqual(Buffer.from(ORIGINAL));
        await expect(store.reopenStoredDocument(entry.doc.id, { ownerWebContentsId: 8 })).rejects.toMatchObject({ code: 'ENOENT' });
        await restart();
        expect.soft(await store.unheldUnsavedDocuments()).not.toContain(entry.doc.id);
        await store.collectStaleDocuments();
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(displaced(pdf))).toBe(false);
        await expect(store.reopenStoredDocument(entry.doc.id, { ownerWebContentsId: 8 })).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('retains the only displaced original when the destination folder disappears during Discard', async () => {
        const folder = await mkdtemp(join(tempRoot, 'volume-'));
        const elsewhere = join(tempRoot, 'disconnected');
        const pdf = join(folder, 'report.pdf');
        await copyFile(join(pdfFixtures, 'report.pdf'), pdf);
        const entry = await store.openDocumentFromFile(pdf, {});
        const staged = await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        await rename(folder, elsewhere);
        await expect(store.discardOpenDocument(entry)).resolves.toBe(true);
        await restart();
        expect(await store.unheldUnsavedDocuments()).not.toContain(entry.doc.id);
        await store.collectStaleDocuments();
        expect(await readFile(join(elsewhere, basename(displaced(pdf))))).toEqual(Buffer.from(ORIGINAL));
        await rename(elsewhere, folder);
        await restart();
        expect(await store.unheldUnsavedDocuments()).not.toContain(entry.doc.id);
        await store.collectStaleDocuments();
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(displaced(pdf))).toBe(false);
        expect(existsSync(staged)).toBe(false);
        expect(existsSync(join(tempRoot, 'store', entry.doc.path('manifest.json')))).toBe(false);
    });

    it('does not acknowledge Discard if its disposition cannot be written', async () => {
        const { pdf, entry } = await openPdf();
        await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        const { port } = entry.doc.store;
        entry.doc.store.port = {
            ...port,
            writeAtomic: (path, bytes) =>
                path === entry.doc.path('manifest.json')
                    ? Promise.reject(new Error('manifest unavailable'))
                    : port.writeAtomic(path, bytes),
        };
        await expect(store.discardOpenDocument(entry)).rejects.toThrow('manifest unavailable');
        await restart();
        expect(await store.unheldUnsavedDocuments()).toContain(entry.doc.id);
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
    });

    it('puts the PDF back when a crash left it displaced and the new bytes not yet installed', async () => {
        const { pdf, entry } = await openPdf();
        await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        const id = entry.doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 8 });

        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(displaced(pdf))).toBe(false);
        expect(reopened.doc.state().dirty).toBe(true);
        expect(await readAll(reopened)).toEqual(EDITED);
    });

    it('keeps a save that finished installing before the crash and acknowledges it', async () => {
        const { pdf, entry } = await openPdf();
        const copy = await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        await rename(copy, pdf);
        const id = entry.doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, {});

        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(existsSync(displaced(pdf))).toBe(false);
        expect(reopened.doc.state().dirty).toBe(false);
        expect(await findKeptOriginal(pdf)).toBeUndefined();
    });

    it('keeps the original beside the PDF when another program changed it after a crashed save installed its bytes', async () => {
        const { pdf, entry } = await openPdf();
        await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        await rename(pdf, displaced(pdf));
        const outside = new TextEncoder().encode(`${new TextDecoder().decode(EDITED)}% appended elsewhere\n`);
        await writeFile(pdf, outside);
        const id = entry.doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, {});

        const kept = join(dirname(pdf), 'report (original).pdf');
        expect(await readFile(kept)).toEqual(Buffer.from(ORIGINAL));
        expect(await readFile(pdf)).toEqual(Buffer.from(outside));
        expect(await findKeptOriginal(pdf)).toBe(kept);
        expect(reopened.doc.state().dirty).toBe(true);
        expect(await readAll(reopened)).toEqual(EDITED);
    });

    it.each([
        ['the PDF it replaced', 'baseline'],
        ['the PDF it replaced, already linked at its displaced name', 'linked'],
        ["a file another program put in the PDF's place", 'foreign'],
    ] as const)('settles a Save a crash cut right after its exchange, the staging name holding %s', async (_holding, state) => {
        const { pdf, entry } = await openPdf();
        const copy = await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        const outside = new TextEncoder().encode('%PDF-1.7\nwritten elsewhere\n%%EOF\n');
        if (state === 'foreign') {
            await rename(await writeTemp('outside.pdf', outside), pdf);
        }
        // What the exchange leaves: the PDF's name holds the staged copy, the staging name the file it displaced.
        const aside = join(tempRoot, 'exchanging');
        await rename(pdf, aside);
        await rename(copy, pdf);
        await rename(aside, copy);
        if (state === 'linked') {
            await link(copy, displaced(pdf));
        }
        const id = entry.doc.id;
        await restart();

        const reopened = await store.reopenStoredDocument(id, {});

        const kept = join(dirname(pdf), 'report (original).pdf');
        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(reopened.doc.state().dirty).toBe(false);
        expect((await readdir(dirname(pdf))).filter((name) => name.startsWith('.') || name.includes('report')).sort()).toEqual(
            state === 'foreign' ? ['report (original).pdf', 'report.pdf'] : ['report.pdf'],
        );
        expect(await findKeptOriginal(pdf)).toBe(state === 'foreign' ? kept : undefined);
        if (state === 'foreign') {
            expect(await readFile(kept)).toEqual(Buffer.from(outside));
        }
    });

    it('keeps a file displaced by exchange when its recovery name already holds a different file', async () => {
        const publication = createDesktopPublication((name) => join(tempRoot, name));
        const pdf = await writeTemp('report.pdf', EDITED);
        const baseline = await writeTemp('.report.pdf.evb-replaced', ORIGINAL);
        const exchanged = await writeTemp('.0123456789abcdef.tmp', SAME_SIZE_OTHER);
        const installed = (await publication.witness(pdf))!;

        await expect(
            publication.settle!({ destination: pdf, witness: installed, temp: exchanged }, await publication.witness(baseline)),
        ).resolves.toBe(installed);

        const kept = join(tempRoot, 'report (original).pdf');
        expect(await readFile(kept)).toEqual(Buffer.from(SAME_SIZE_OTHER));
        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(existsSync(exchanged)).toBe(false);
        expect(existsSync(baseline)).toBe(false);
        expect(await findKeptOriginal(pdf)).toBe(kept);
    });

    it.each([true, false])(
        'settles an interrupted Save before a Save As elsewhere, or keeps it to settle later (PDF readable: %s)',
        async (readable) => {
            const { pdf, entry } = await openPdf();
            await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
            // The Save moved the PDF aside and stopped before installing its bytes.
            await rename(pdf, displaced(pdf));
            const { publication } = entry.doc.store;
            const real = { ...publication };
            const unreadable = (destination: string) => !readable && destination === pdf;
            publication.witness = (destination, content) =>
                unreadable(destination) ? Promise.reject(new Error('EACCES')) : real.witness(destination, content);
            if (real.settle) {
                publication.settle = (record, baseline) =>
                    unreadable(record.destination) ? Promise.reject(new Error('EACCES')) : real.settle!(record, baseline);
            }
            const copy = join(tempRoot, 'copy.pdf');
            try {
                expect(await store.saveOpenDocument(entry, store.documentRevisionToken(entry), { saveAs: copy })).toMatchObject({
                    status: 'saved',
                });
            } finally {
                Object.assign(publication, real);
            }
            expect(await readFile(copy)).toEqual(Buffer.from(EDITED));
            expect(existsSync(pdf)).toBe(readable);
            expect(entry.doc.snapshot().unsettled?.map((record) => record.destination)).toEqual(readable ? undefined : [pdf]);
            const id = entry.doc.id;
            await restart();

            expect((await store.reopenStoredDocument(id, { ownerWebContentsId: 8 })).doc.snapshot().unsettled).toBeUndefined();
            expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
            expect(existsSync(displaced(pdf))).toBe(false);
            expect(await findKeptOriginal(pdf)).toBeUndefined();
        },
    );

    it('restores an existing Windows Save As target from its atomicReplace journal on reopen, and refuses to overwrite a foreign recreation (#2107 D1)', async () => {
        const originalPlatform = process.platform;
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        try {
            // Case 1: Crash after Windows fallback moved `copy.pdf -> copy.pdf.bak-*` and before promoting staged temp.
            const { entry } = await openPdf();
            const existingTargetBytes = new TextEncoder().encode('%PDF-1.7\nexisting copy bytes\n%%EOF\n');
            const target = await writeTemp('copy.pdf', existingTargetBytes);
            await store.commitDocumentMutation(
                entry,
                store.documentRevisionToken(entry),
                { kind: 'rewrite', source: editedFixture },
                'write',
            );
            const stagedTemp = join(dirname(target), '.0123456789abcdef.tmp');
            await writeFile(stagedTemp, await readAll(entry));
            const backupPath = `${target}.bak-deadbeef01234567`;
            const journalPath = `${target}.evb-atomic-replace.json`;
            const destinationWitness = await capturePathSaveWitness(target);
            const sourceWitness = await capturePathSaveWitness(stagedTemp);
            const stagedMetadataWitness = (await entry.doc.store.publication.witness(stagedTemp))!;
            await writeFile(
                journalPath,
                `${JSON.stringify({
                    version: 1,
                    sourcePath: stagedTemp,
                    destinationPath: target,
                    backupPath,
                    destinationSnapshot: destinationWitness!.getSnapshotForJournal(),
                    sourceSnapshot: sourceWitness!.getSnapshotForJournal(),
                })}\n`,
                'utf8',
            );
            // Record Save As pendingPublish, then move target aside without promoting stagedTemp.
            await entry.doc.run(async () => {
                const current = (await entry.doc.ensureCurrent())!;
                await entry.doc.commit({
                    ...entry.doc.snapshot(),
                    current: { ...current, witness: stagedMetadataWitness },
                    pendingPublish: { destination: target, witness: stagedMetadataWitness, temp: stagedTemp },
                });
            });
            await rename(target, backupPath);
            expect(existsSync(target)).toBe(false);
            const id = entry.doc.id;
            await restart();

            const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
            expect(existsSync(target)).toBe(true);
            expect(await readFile(target)).toEqual(Buffer.from(existingTargetBytes));
            expect(existsSync(backupPath)).toBe(false);
            expect(existsSync(journalPath)).toBe(false);
            expect(existsSync(stagedTemp)).toBe(false);
            expect(reopened.doc.snapshot().pendingPublish).toBeUndefined();
            expect(reopened.doc.state().dirty).toBe(true);
            expect(await readAll(reopened)).toEqual(EDITED);

            // Case 2: If a foreign writer recreated `target` before reopen while the journal + backup exist,
            // recovery refuses to overwrite the foreign file and keeps pendingPublish unsettled.
            const foreignTarget = await writeTemp('foreign-copy.pdf', existingTargetBytes);
            const foreignStaged = join(dirname(foreignTarget), '.fedcba9876543210.tmp');
            await writeFile(foreignStaged, EDITED);
            const foreignBackup = `${foreignTarget}.bak-1122334455667788`;
            const foreignJournal = `${foreignTarget}.evb-atomic-replace.json`;
            const foreignDestWitness = await capturePathSaveWitness(foreignTarget);
            const foreignSrcWitness = await capturePathSaveWitness(foreignStaged);
            const foreignStagedMeta = (await reopened.doc.store.publication.witness(foreignStaged))!;
            await writeFile(
                foreignJournal,
                `${JSON.stringify({
                    version: 1,
                    sourcePath: foreignStaged,
                    destinationPath: foreignTarget,
                    backupPath: foreignBackup,
                    destinationSnapshot: foreignDestWitness!.getSnapshotForJournal(),
                    sourceSnapshot: foreignSrcWitness!.getSnapshotForJournal(),
                })}\n`,
                'utf8',
            );
            await reopened.doc.run(async () => {
                const current = (await reopened.doc.ensureCurrent())!;
                await reopened.doc.commit({
                    ...reopened.doc.snapshot(),
                    current: { ...current, witness: foreignStagedMeta },
                    pendingPublish: { destination: foreignTarget, witness: foreignStagedMeta, temp: foreignStaged },
                });
            });
            await rename(foreignTarget, foreignBackup);
            const foreignCreated = new TextEncoder().encode('%PDF-1.7\nforeign recreated bytes\n%%EOF\n');
            await writeFile(foreignTarget, foreignCreated);
            await restart();

            const reopenedForeign = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
            expect(await readFile(foreignTarget)).toEqual(Buffer.from(foreignCreated));
            expect(existsSync(foreignJournal)).toBe(true);
            expect(existsSync(foreignBackup)).toBe(true);
            expect(reopenedForeign.doc.snapshot().pendingPublish).toEqual({
                destination: foreignTarget,
                witness: foreignStagedMeta,
                temp: foreignStaged,
            });

            // Case 3 (S1): A journal naming an arbitrary backupPath outside `<target>.bak-<16 hex>` is rejected
            // without moving or unlinking that outside file.
            const outsideVictim = await writeTemp('outside-victim.pdf', existingTargetBytes);
            const tamperedTarget = join(tempRoot, 'tampered-target.pdf');
            const tamperedJournal = `${tamperedTarget}.evb-atomic-replace.json`;
            await writeFile(
                tamperedJournal,
                `${JSON.stringify({
                    version: 1,
                    sourcePath: foreignStaged,
                    destinationPath: tamperedTarget,
                    backupPath: outsideVictim,
                    destinationSnapshot: foreignDestWitness!.getSnapshotForJournal(),
                    sourceSnapshot: foreignSrcWitness!.getSnapshotForJournal(),
                })}\n`,
                'utf8',
            );
            const pub = createDesktopPublication((name) => join(tempRoot, name));
            await expect(pub.settle!({ destination: tamperedTarget, witness: foreignStagedMeta }, null)).rejects.toThrow(
                'Windows atomic replace journal is invalid',
            );
            expect(existsSync(outsideVictim)).toBe(true);
            expect(await readFile(outsideVictim)).toEqual(Buffer.from(existingTargetBytes));
            expect(existsSync(tamperedTarget)).toBe(false);
        } finally {
            Object.defineProperty(process, 'platform', { configurable: true, value: originalPlatform });
        }
    });

    it("commits a native tool's output as the next revision without copying the document first, and drops it when the tool fails", async () => {
        const { pdf, entry } = await openPdf();
        const before = store.documentRevisionToken(entry);
        const appendLine = (line: string) => async (input: string, output: string) => {
            await writeFile(output, Buffer.concat([await readFile(input), Buffer.from(line)]));
        };

        let failedOutput = '';
        await expect(
            store.rewriteDocument(
                entry,
                async (_input, output) => {
                    failedOutput = output;
                    await writeFile(output, 'partial');
                    throw new Error('native tool failed');
                },
                'page-ops',
            ),
        ).rejects.toThrow('native tool failed');
        expect(existsSync(failedOutput)).toBe(false);
        expect(store.documentRevisionToken(entry)).toBe(before);

        const inputs: string[] = [];
        await store.rewriteDocument(
            entry,
            async (input, output) => {
                inputs.push(input);
                await appendLine('% first\n')(input, output);
            },
            'page-ops',
        );
        await store.rewriteDocument(
            entry,
            async (input, output) => {
                inputs.push(input);
                await appendLine('% second\n')(input, output);
            },
            'page-ops',
        );

        expect(Buffer.from(await readAll(entry)).toString()).toBe(`${Buffer.from(ORIGINAL).toString()}% first\n% second\n`);
        expect(store.documentRevisionToken(entry)).not.toBe(before);
        // The first rewrite read the person's file itself; the second read the revision the first wrote.
        expect(inputs[0]).toBe(pdf);
        expect(dirname(inputs[1]!)).toBe(dirname(entry.ref));
        // The current revision and the one it replaced, kept for its undo; nothing else is copied or kept.
        expect((await readdir(dirname(entry.ref))).filter((name) => name.startsWith('r')).sort()).toEqual(['r2.pdf', 'r3.pdf']);
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
    });

    // The drafts commit when the edit is accepted; the window's layout may still describe the document as clean.
    it.each([true, false])(
        'offers unsaved annotations again after a restart, bound to the revision they were captured on (layout dirty: %s)',
        async (layoutDirty) => {
            const { pdf, entry } = await openPdf();
            const paneId = requirePaneId('pane-1');
            const tabId = requireTabId('tab-1');
            const token = store.documentRevisionToken(entry);
            const drafts = {
                artifactId: 'artifact-1',
                documentInstanceId: 'instance-1',
                workingCopyRef: entry.ref as never,
                workingByteRevision: token,
                annotationMutationGeneration: 4,
                payload: { entities: [{ kind: 'note', text: 'unsaved' }] },
            };
            const checkpoint: IWorkspaceCheckpoint = {
                version: 1,
                capturedAt: requireEpochMs(Date.now()),
                activePaneId: paneId,
                activeTabId: tabId,
                layout: { type: 'leaf', paneId },
                panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
                tabs: [
                    {
                        tabId,
                        paneId,
                        fileName: 'report.pdf',
                        sourceRef: pdf as never,
                        workingCopyRef: entry.ref as never,
                        isDirty: layoutDirty,
                        isDjvu: false,
                        currentPage: 3,
                        zoom: 1.5,
                        zoomMode: null,
                    },
                ],
            };

            expect(await checkpoints.saveWorkspaceCheckpoint(checkpoint, 7)).toBe(true);
            expect(await checkpoints.setWorkspaceDocumentDrafts(drafts, 7)).toBe(true);
            await restart();
            const claimed = await checkpoints.claimWorkspaceCheckpoint(9);

            const tab = claimed?.tabs[0];
            expect(tab).toMatchObject({ workingCopyRef: entry.ref, sourceRef: pdf, isDirty: true, currentPage: 3 });
            expect(tab?.annotationRecovery).toMatchObject({
                workingByteRevision: token,
                payload: { entities: [{ kind: 'note', text: 'unsaved' }] },
            });
            const reopened = store.getWorkingCopyBackingEntry(entry.ref, 9);
            expect(reopened && store.documentRevisionToken(reopened)).toBe(token);
            expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
        },
    );

    it('defers clean shown documents on first OOM recovery while preserving unsaved drafts', async () => {
        const cleanPdf = await writeTemp('clean-large.pdf', ORIGINAL);
        const cleanEntry = await store.openDocumentFromFile(cleanPdf, { ownerWebContentsId: 7 });
        const dirtyPdf = await writeTemp('dirty-drafts.pdf', EDITED);
        const dirtyEntry = await store.openDocumentFromFile(dirtyPdf, { ownerWebContentsId: 7 });
        const dirtyToken = store.documentRevisionToken(dirtyEntry);

        const paneLeft = requirePaneId('pane-left');
        const paneRight = requirePaneId('pane-right');
        const cleanTabId = requireTabId('tab-clean');
        const dirtyTabId = requireTabId('tab-dirty');
        const checkpoint: IWorkspaceCheckpoint = {
            version: 1,
            capturedAt: requireEpochMs(Date.now()),
            activePaneId: paneLeft,
            activeTabId: cleanTabId,
            layout: { type: 'leaf', paneId: paneLeft },
            panes: [
                { paneId: paneLeft, tabIds: [cleanTabId], activeTabId: cleanTabId },
                { paneId: paneRight, tabIds: [dirtyTabId], activeTabId: dirtyTabId },
            ],
            tabs: [
                {
                    tabId: cleanTabId,
                    paneId: paneLeft,
                    fileName: 'clean-large.pdf',
                    sourceRef: cleanPdf as never,
                    workingCopyRef: cleanEntry.ref as never,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: null,
                },
                {
                    tabId: dirtyTabId,
                    paneId: paneRight,
                    fileName: 'dirty-drafts.pdf',
                    sourceRef: dirtyPdf as never,
                    workingCopyRef: dirtyEntry.ref as never,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: 2,
                    zoom: 1.25,
                    zoomMode: null,
                },
            ],
        };

        expect(await checkpoints.saveWorkspaceCheckpoint(checkpoint, 7)).toBe(true);
        expect(
            await checkpoints.setWorkspaceDocumentDrafts(
                {
                    artifactId: 'artifact-oom',
                    documentInstanceId: 'instance-oom',
                    workingCopyRef: dirtyEntry.ref as never,
                    workingByteRevision: dirtyToken,
                    annotationMutationGeneration: 1,
                    payload: { entities: [{ kind: 'note', text: 'must survive oom' }] },
                },
                7,
            ),
        ).toBe(true);

        expect(await checkpoints.deferCleanCheckpointDocumentsForOomRecovery(7, undefined, () => false)).toBe(false);
        expect(await checkpoints.deferCleanCheckpointDocumentsForOomRecovery(7)).toBe(true);
        await restart();
        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);

        expect(claimed?.notReopened).toEqual([{ fileName: 'clean-large.pdf', sourceRef: cleanPdf }]);
        const claimedClean = claimed?.tabs.find((tab) => tab.tabId === cleanTabId);
        expect(claimedClean).toMatchObject({ fileName: null, sourceRef: null, workingCopyRef: null, isDirty: false });
        const claimedDirty = claimed?.tabs.find((tab) => tab.tabId === dirtyTabId);
        expect(claimedDirty).toMatchObject({
            fileName: 'dirty-drafts.pdf',
            sourceRef: dirtyPdf,
            workingCopyRef: dirtyEntry.ref,
            isDirty: true,
            annotationRecovery: {
                workingByteRevision: dirtyToken,
                payload: { entities: [{ kind: 'note', text: 'must survive oom' }] },
            },
        });
    });

    it('ignores a malformed persisted draft envelope without losing the reopened document, draft file, or healthy sibling tab', async () => {
        const healthyPdf = await writeTemp('healthy.pdf', ORIGINAL);
        const healthyEntry = await store.openDocumentFromFile(healthyPdf, { ownerWebContentsId: 7 });
        const malformedPdf = await writeTemp('malformed.pdf', EDITED);
        const malformedEntry = await store.openDocumentFromFile(malformedPdf, { ownerWebContentsId: 7 });

        const paneId = requirePaneId('pane-1');
        const healthyTabId = requireTabId('tab-healthy');
        const malformedTabId = requireTabId('tab-malformed');
        const healthyToken = store.documentRevisionToken(healthyEntry);
        const healthyDrafts = {
            artifactId: 'artifact-healthy',
            documentInstanceId: 'instance-healthy',
            workingCopyRef: healthyEntry.ref as never,
            workingByteRevision: healthyToken,
            annotationMutationGeneration: 2,
            payload: { entities: [{ kind: 'note', text: 'healthy note' }] },
        };
        const checkpoint: IWorkspaceCheckpoint = {
            version: 1,
            capturedAt: requireEpochMs(Date.now()),
            activePaneId: paneId,
            activeTabId: healthyTabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [healthyTabId, malformedTabId], activeTabId: healthyTabId }],
            tabs: [
                {
                    tabId: healthyTabId,
                    paneId,
                    fileName: 'healthy.pdf',
                    sourceRef: healthyPdf as never,
                    workingCopyRef: healthyEntry.ref as never,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: null,
                },
                {
                    tabId: malformedTabId,
                    paneId,
                    fileName: 'malformed.pdf',
                    sourceRef: malformedPdf as never,
                    workingCopyRef: malformedEntry.ref as never,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: 2,
                    zoom: 1,
                    zoomMode: null,
                },
            ],
        };

        expect(await checkpoints.saveWorkspaceCheckpoint(checkpoint, 7)).toBe(true);
        expect(await checkpoints.setWorkspaceDocumentDrafts(healthyDrafts, 7)).toBe(true);
        const malformedDraftEnvelope = {
            annotationRecovery: {
                artifactId: 'invalid artifact id with spaces',
                documentInstanceId: '',
                workingCopyRef: 123,
                workingByteRevision: '',
                annotationMutationGeneration: -1,
                payload: { entities: [{ kind: 'note', text: 'kept on disk' }] },
            },
        };
        expect(await store.setOpenDocumentDrafts(malformedEntry, store.documentRevisionToken(malformedEntry), malformedDraftEnvelope)).toBe(
            'stored',
        );

        const malformedManifest = JSON.parse(
            await readFile(join(tempRoot, 'store', 'documents', malformedEntry.doc.id, 'manifest.json'), 'utf8'),
        ) as { drafts?: string };
        expect(malformedManifest.drafts).toBeDefined();
        const malformedDraftPath = join(tempRoot, 'store', 'documents', malformedEntry.doc.id, malformedManifest.drafts!);
        const draftBytesBefore = await readFile(malformedDraftPath);

        await restart();
        diagnosticLog.warn.mockClear();
        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);

        expect(claimed).not.toBeNull();
        expect(claimed?.tabs).toHaveLength(2);

        const claimedHealthy = claimed?.tabs.find((tab) => tab.tabId === healthyTabId);
        expect(claimedHealthy).toMatchObject({
            workingCopyRef: healthyEntry.ref,
            sourceRef: healthyPdf,
            isDirty: true,
            annotationRecovery: {
                artifactId: 'artifact-healthy',
                workingCopyRef: healthyEntry.ref,
                workingByteRevision: healthyToken,
                payload: { entities: [{ kind: 'note', text: 'healthy note' }] },
            },
        });
        expect(claimedHealthy?.workingCopyLost).toBeUndefined();
        expect(claimedHealthy?.annotationRecoveryInvalid).toBeUndefined();

        const claimedMalformed = claimed?.tabs.find((tab) => tab.tabId === malformedTabId);
        expect(claimedMalformed).toMatchObject({
            workingCopyRef: malformedEntry.ref,
            sourceRef: malformedPdf,
            isDirty: true,
            annotationRecoveryInvalid: true,
        });
        expect(claimedMalformed?.annotationRecovery).toBeUndefined();
        expect(claimedMalformed?.workingCopyLost).toBeUndefined();

        const reopenedMalformed = store.requireOpenDocument(malformedEntry.ref, 9);
        expect(await readAll(reopenedMalformed)).toEqual(EDITED);
        expect(await readFile(malformedDraftPath)).toEqual(draftBytesBefore);
        expect(diagnosticLog.warn).toHaveBeenCalledWith('Ignored malformed persisted workspace drafts; kept document and draft file', {
            documentsDir: 'documents',
            directory: malformedEntry.doc.id,
            issue: expect.stringContaining('invalid artifact id with spaces'),
        });

        // Renderer startup finishes opening the tab and sends a payload-free clear;
        // both clears and overwrites must be refused (false) so commitDrafts blocks
        // subsequent page mutations from deleting the rejected draft file on disk.
        const reopenedRevision = store.documentRevisionToken(reopenedMalformed);
        expect(
            await checkpoints.setWorkspaceDocumentDrafts(
                {
                    artifactId: 'document-drafts',
                    documentInstanceId: 'instance-reopened',
                    workingCopyRef: malformedEntry.ref as never,
                    workingByteRevision: reopenedRevision,
                    annotationMutationGeneration: 0,
                },
                9,
            ),
        ).toBe(false);
        expect(await readFile(malformedDraftPath)).toEqual(draftBytesBefore);
        expect(reopenedMalformed.doc.state().drafts).toEqual(malformedDraftEnvelope);

        expect(
            await checkpoints.setWorkspaceDocumentDrafts(
                {
                    artifactId: 'document-drafts',
                    documentInstanceId: 'instance-reopened',
                    workingCopyRef: malformedEntry.ref as never,
                    workingByteRevision: reopenedRevision,
                    annotationMutationGeneration: 1,
                    payload: { entities: [{ kind: 'note', text: 'must not overwrite' }] },
                },
                9,
            ),
        ).toBe(false);
        expect(await readFile(malformedDraftPath)).toEqual(draftBytesBefore);
        expect(reopenedMalformed.doc.state().drafts).toEqual(malformedDraftEnvelope);
    });

    it("clears a document's drafts when the working bytes hold everything, and refuses drafts of an outdated revision", async () => {
        const { entry } = await openPdf();
        const drafts = {
            artifactId: 'artifact-1',
            documentInstanceId: 'instance-1',
            workingCopyRef: entry.ref as never,
            workingByteRevision: store.documentRevisionToken(entry),
            annotationMutationGeneration: 1,
        };
        expect(await checkpoints.setWorkspaceDocumentDrafts({ ...drafts, payload: { entities: [] } }, 7)).toBe(true);
        expect(entry.doc.state()).toMatchObject({ dirty: true });
        expect(await checkpoints.setWorkspaceDocumentDrafts(drafts, 7)).toBe(true);
        expect(entry.doc.state()).toMatchObject({ drafts: undefined, dirty: false });
        expect(await checkpoints.setWorkspaceDocumentDrafts({ ...drafts, workingByteRevision: '2' as never, payload: {} }, 7)).toBe(false);
        expect(entry.doc.state().drafts).toBeUndefined();
    });

    it('restores a tab whose unsaved bytes are missing as unsaved, showing the PDF as saved, until a start finds them', async () => {
        const { pdf, entry } = await openPdf();
        await store.commitDocumentMutation(
            entry,
            '1' as never,
            { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) },
            'write',
        );
        const paneId = requirePaneId('pane-1');
        const tabId = requireTabId('tab-1');
        const checkpoint: IWorkspaceCheckpoint = {
            version: 1,
            capturedAt: requireEpochMs(Date.now()),
            activePaneId: paneId,
            activeTabId: tabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
            tabs: [
                {
                    tabId,
                    paneId,
                    fileName: 'report.pdf',
                    sourceRef: pdf as never,
                    workingCopyRef: entry.ref as never,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: null,
                    zoom: null,
                    zoomMode: null,
                },
            ],
        };
        await checkpoints.saveWorkspaceCheckpoint(checkpoint, 7);
        const revision = join(dirname(entry.ref), entry.doc.state().current!.file);
        await restart();
        await rename(revision, `${revision}.away`);

        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);
        expect(claimed?.tabs[0]).toMatchObject({ workingCopyRef: entry.ref, sourceRef: pdf, isDirty: true, workingCopyLost: true });
        const standIn = store.requireOpenDocument(entry.ref, 9);
        expect(await readAll(standIn)).toEqual(ORIGINAL);
        await expect(store.saveOpenDocument(standIn, '1' as never)).rejects.toThrow('missing or cut short');
        // The damaged document takes no drafts: its directory stays as it is for a start that can read it.
        expect(
            await checkpoints.setWorkspaceDocumentDrafts(
                {
                    artifactId: 'artifact-1',
                    documentInstanceId: 'instance-1',
                    workingCopyRef: entry.ref as never,
                    workingByteRevision: '1',
                    annotationMutationGeneration: 1,
                    payload: { entities: [] },
                },
                9,
            ),
        ).toBe(true);
        expect(existsSync(revision)).toBe(false);

        await restart();
        await rename(`${revision}.away`, revision);
        expect((await checkpoints.claimWorkspaceCheckpoint(11))?.tabs[0]).toMatchObject({ workingCopyRef: entry.ref, isDirty: true });
        expect(await readAll(store.requireOpenDocument(entry.ref, 11))).toEqual(EDITED);
        expect(await readFile(pdf)).toEqual(Buffer.from(ORIGINAL));
    });

    it('collects documents no window holds and no checkpoint names, keeping the ones a checkpoint names', async () => {
        const { entry } = await openPdf();
        const snapshot = await store.forkOpenDocument(entry, 7);
        await store.setOpenDocumentDrafts(entry, store.documentRevisionToken(entry), { annotationRecovery: {} });
        const paneId = requirePaneId('pane-1');
        const tabId = requireTabId('tab-1');
        await checkpoints.saveWorkspaceCheckpoint(
            {
                version: 1,
                capturedAt: requireEpochMs(Date.now()),
                activePaneId: paneId,
                activeTabId: tabId,
                layout: { type: 'leaf', paneId },
                panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
                tabs: [
                    {
                        tabId,
                        paneId,
                        fileName: 'report.pdf',
                        sourceRef: null,
                        workingCopyRef: entry.ref as never,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: null,
                        zoom: null,
                        zoomMode: null,
                    },
                ],
            },
            7,
        );
        await restart();

        expect(await store.collectStaleDocuments()).toBe(1);
        expect(existsSync(dirname(snapshot.ref))).toBe(false);
        expect(existsSync(dirname(entry.ref))).toBe(true);
    });

    it('keeps unsaved work no checkpoint names and offers it at the next claim', async () => {
        const entry = await store.createDocumentFromSource(new TextEncoder().encode('UNSAVED'), { ext: 'pdf', ownerWebContentsId: 7 });
        await entry.doc.setDrafts(1, { note: 'committed before any checkpoint named it' });
        await restart();

        expect(await store.collectStaleDocuments()).toBe(0);
        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);
        expect(claimed?.tabs).toMatchObject([{ workingCopyRef: entry.ref, isDirty: true, requiresSaveAsOnFirstSave: true }]);
        expect(claimed?.panes[0]?.tabIds).toEqual([claimed?.tabs[0]?.tabId]);
        expect(store.requireOpenDocument(entry.ref, 9).doc.state().drafts).toEqual({ note: 'committed before any checkpoint named it' });
    });

    it("names a document in its window's checkpoint before its first edit, so a crash before the next checkpoint loses nothing", async () => {
        const { pdf, entry } = await openPdf();
        await store.rewriteDocument(entry, async (_input, output) => writeFile(output, EDITED), 'page-ops');
        await restart();

        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);
        expect(claimed?.tabs).toMatchObject([{ workingCopyRef: entry.ref, sourceRef: pdf, fileName: 'report.pdf', isDirty: true }]);
        expect(await readAll(store.requireOpenDocument(entry.ref, 9))).toEqual(EDITED);
        expect(await checkpoints.hasRecoverableWorkspaceCheckpoints(10)).toBe(false);
    });

    it('opens nothing while the startup collection runs, so it never removes a directory changing owner', async () => {
        const { entry } = await openPdf();
        const id = entry.doc.id;
        await restart();
        const docStore = store.getDocumentStore();
        const { port } = docStore;
        const removing = gate();
        const go = gate();
        docStore.port = {
            ...port,
            remove: async (target) => {
                if (target === `documents/${id}`) {
                    removing.resolve();
                    await go.promise;
                }
                return port.remove(target);
            },
        };
        const collecting = store.collectStaleDocuments();
        await removing.promise;
        let reopened = false;
        const reopening = store.reopenStoredDocument(id, { ownerWebContentsId: 7 }).then(
            () => {
                reopened = true;
            },
            () => undefined,
        );
        await new Promise((resolve) => setImmediate(resolve));
        expect(reopened).toBe(false);

        go.resolve();
        expect(await collecting).toBe(1);
        await reopening;
        expect(reopened).toBe(false);
        expect(existsSync(dirname(entry.ref))).toBe(false);
    });

    it('stops an operation reading a closing document before its files go', async () => {
        const { entry } = await openPdf();
        let stopped = false;
        const reader = registerMainOperation({
            kind: 'abortable-work',
            ownerWebContentsId: 7,
            workingCopyPath: entry.ref,
            cancel: () => {
                stopped = true;
                reader.complete();
            },
        });

        expect(await store.cleanupWorkingCopy(entry.ref, 8)).toBe(false);
        expect(await store.cleanupWorkingCopy(entry.ref, 7)).toBe(true);

        expect(stopped).toBe(true);
        expect(existsSync(dirname(entry.ref))).toBe(false);
    });

    it('reads a document only for the window that owns it', async () => {
        const { entry } = await openPdf();

        expect(await handleFileReadRange({ senderId: 7 }, entry.ref, 0, 8)).toEqual(ORIGINAL.subarray(0, 8));
        await expect(handleFileReadRange({ senderId: 8 }, entry.ref, 0, 8)).rejects.toThrow('reads only allowed');
    });
});

describe('#353 Save on a volume whose renames renumber files (FAT32 under Windows)', () => {
    // FAT32 keeps modification times to two seconds; the PDF and another program's file share this one.
    const WRITTEN = new Date('2026-11-20T10:00:00Z');
    const SAME_SIZE = new TextEncoder().encode('%PDF-1.7\nforeign! bytes\n%%EOF\n');

    beforeEach(() => {
        fat32.dir = tempRoot;
        fat32.names.clear();
    });

    afterEach(() => {
        fat32.dir = '';
        fat32.afterCheck = undefined;
    });

    async function openOnFat32() {
        const pdf = await writeTemp('report.pdf', ORIGINAL);
        await utimes(pdf, WRITTEN, WRITTEN);
        return { pdf, entry: await store.openDocumentFromFile(pdf, { ownerWebContentsId: 7 }) };
    }

    const besidePdf = async (pdf: string) =>
        (await readdir(dirname(pdf))).filter((name) => name.startsWith('.') || name.includes('report')).sort();

    it('refuses a renumbered Save when another writer appends during the content check', async () => {
        const publication = createDesktopPublication((name) => join(tempRoot, name));
        const pdf = await writeTemp('report.pdf', ORIGINAL);
        await writeTemp('edited.pdf', EDITED);
        const file = await createNodeStorePort(tempRoot).open('edited.pdf');
        const expected = await publication.witness(pdf);
        const outside = '% appended elsewhere\n';
        const open = vi.mocked(fsPromises.open).getMockImplementation()!;
        vi.mocked(fsPromises.open).mockImplementation(async (path, flags, mode) => {
            const handle = await open(path, flags, mode);
            if (path === pdf && flags === 'r') {
                const read = handle.read.bind(handle);
                handle.read = (async (...args: Parameters<typeof read>) => {
                    const result = await read(...args);
                    if (
                        result.bytesRead === EDITED.byteLength &&
                        result.buffer instanceof Uint8Array &&
                        Buffer.from(result.buffer).equals(Buffer.from(EDITED))
                    ) {
                        await appendFile(pdf, outside);
                    }
                    return result;
                }) as typeof handle.read;
            }
            return handle;
        });

        try {
            const kept = join(tempRoot, 'report (original).pdf');
            await expect(
                publication.publish(pdf, { path: 'edited.pdf', file, length: EDITED.byteLength }, expected, async () => undefined),
            ).resolves.toEqual({ status: 'conflict', keptOriginal: kept });
            expect(await readFile(pdf)).toEqual(Buffer.concat([EDITED, Buffer.from(outside)]));
            expect(await readFile(kept)).toEqual(Buffer.from(ORIGINAL));
            expect(await besidePdf(pdf)).toEqual(['report (original).pdf', 'report.pdf']);
        } finally {
            vi.mocked(fsPromises.open).mockImplementation(open);
            await file.close();
        }
    });

    it("keeps a file of the same size and time that another program put in the PDF's place after the check", async () => {
        const { pdf, entry } = await openOnFat32();
        fat32.afterCheck = () => {
            const outside = join(tempRoot, 'outside.pdf');
            const displacedByOther = join(tempRoot, 'displaced-by-other.pdf');
            writeFileSync(outside, SAME_SIZE);
            utimesSync(outside, WRITTEN, WRITTEN);
            // Windows refuses MoveFileExW(REPLACE_EXISTING) onto an open target,
            // while moving the open file aside first (permitted by FILE_SHARE_DELETE) succeeds.
            renameSync(pdf, displacedByOther);
            renameSync(outside, pdf);
        };

        const result = await store.saveOpenDocument(entry, '1' as never, {
            commit: { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) },
        });

        const kept = join(dirname(pdf), 'report (original).pdf');
        expect(fat32.afterCheck).toBeUndefined();
        expect(result).toMatchObject({ status: 'saved', keptOriginal: kept });
        expect(await readFile(kept)).toEqual(Buffer.from(SAME_SIZE));
        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(await besidePdf(pdf)).toEqual(['report (original).pdf', 'report.pdf']);
        expect(await findKeptOriginal(pdf)).toBe(kept);
    });

    it('adopts a renumbered FAT32 Save that crashed before acknowledgement without false conflict, and rejects same-size foreign bytes (#2107 D2)', async () => {
        const withoutInode = (witness: string) => witness.slice(0, witness.lastIndexOf(':'));

        // Case 1: Save installed `EDITED` under a renumbered inode and crashed before manifest acknowledgement -> cold reopen adopts it.
        {
            const { pdf, entry } = await openOnFat32();
            const stagedCopy = await crashDuringPublish(entry, await writeTemp('edited-fat32.pdf', EDITED));
            await rename(pdf, displaced(pdf));
            await rename(stagedCopy, pdf);
            const id = entry.doc.id;
            await restart();

            const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
            expect(reopened.doc.snapshot().pendingPublish).toBeUndefined();
            expect(reopened.doc.state().dirty).toBe(false);
            expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));

            const secondEdit = new TextEncoder().encode('%PDF-1.7\nsecond edit!\n%%EOF\n');
            const saved = await store.saveOpenDocument(reopened, store.documentRevisionToken(reopened), {
                commit: { kind: 'rewrite', source: await writeTemp('edited-fat32-2.pdf', secondEdit) },
            });
            expect(saved).toMatchObject({ status: 'saved' });
            expect(await readFile(pdf)).toEqual(Buffer.from(secondEdit));
            await restart();
        }

        // Case 2 (S3): Intermediate edit followed by a live Save with another commit right after an unacknowledged FAT32 Save
        // retains the pending revision in history until settlement so Save succeeds without false conflict.
        {
            const pdf = await writeTemp('live-second-save-fat32.pdf', ORIGINAL);
            await utimes(pdf, WRITTEN, WRITTEN);
            const entry = await store.openDocumentFromFile(pdf, { ownerWebContentsId: 7 });
            const stagedCopy = await crashDuringPublish(entry, await writeTemp('edited-fat32-live.pdf', EDITED));
            await rename(pdf, displaced(pdf));
            await rename(stagedCopy, pdf);

            const intermediateEdit = new TextEncoder().encode('%PDF-1.7\nintermediate edit\n%%EOF\n');
            await store.commitDocumentMutation(
                entry,
                store.documentRevisionToken(entry),
                { kind: 'rewrite', source: await writeTemp('edited-fat32-mid.pdf', intermediateEdit) },
                'write',
            );
            const thirdEdit = new TextEncoder().encode('%PDF-1.7\nthird live edit\n%%EOF\n');
            const saved = await store.saveOpenDocument(entry, store.documentRevisionToken(entry), {
                commit: { kind: 'rewrite', source: await writeTemp('edited-fat32-live-2.pdf', thirdEdit) },
            });
            expect(saved).toMatchObject({ status: 'saved' });
            expect(await readFile(pdf)).toEqual(Buffer.from(thirdEdit));
            await restart();
        }

        // Case 3 (S6): Foreign writer installed bytes of identical length to EDITED (28 bytes) and exact mtimeNs (differing only by inode) -> must enter hash check and NOT adopt.
        {
            const sameSizeAsEdited = new TextEncoder().encode('%PDF-1.7\nFOREIGNBYTES\n%%EOF\n');
            expect(sameSizeAsEdited.byteLength).toBe(EDITED.byteLength);
            const pdf = await writeTemp('foreign-fat32.pdf', ORIGINAL);
            await utimes(pdf, WRITTEN, WRITTEN);
            const entry = await store.openDocumentFromFile(pdf, { ownerWebContentsId: 7 });
            await store.commitDocumentMutation(
                entry,
                store.documentRevisionToken(entry),
                { kind: 'rewrite', source: await writeTemp('edited-fat32-foreign.pdf', EDITED) },
                'write',
            );
            const stagedCopy = join(dirname(pdf), '.0123456789abcdef.tmp');
            await writeFile(stagedCopy, await readAll(entry));
            await utimes(stagedCopy, WRITTEN, WRITTEN);
            const stagedWitness = (await entry.doc.store.publication.witness(stagedCopy))!;
            await entry.doc.run(async () => {
                const current = (await entry.doc.ensureCurrent())!;
                await entry.doc.commit({
                    ...entry.doc.snapshot(),
                    current: { ...current, witness: stagedWitness },
                    pendingPublish: { destination: pdf, witness: stagedWitness, temp: stagedCopy },
                });
            });
            await rename(pdf, displaced(pdf));
            await writeFile(pdf, sameSizeAsEdited);
            await utimes(pdf, WRITTEN, WRITTEN);
            const foreignWitness = (await entry.doc.store.publication.witness(pdf))!;
            // Prove the witnesses differ ONLY by inode so `renumbered()` and content hashing are guaranteed to execute.
            expect(foreignWitness).not.toBe(stagedWitness);
            expect(withoutInode(foreignWitness)).toBe(withoutInode(stagedWitness));

            const id = entry.doc.id;
            await restart();

            const reopened = await store.reopenStoredDocument(id, { ownerWebContentsId: 7 });
            expect(reopened.doc.snapshot().pendingPublish).toBeUndefined();
            expect(reopened.doc.state().dirty).toBe(true);
            expect(await readFile(pdf)).toEqual(Buffer.from(sameSizeAsEdited));
            const nextSave = await store.saveOpenDocument(reopened, store.documentRevisionToken(reopened));
            expect(nextSave).toMatchObject({ status: 'conflict' });
            expect(await readFile(pdf)).toEqual(Buffer.from(sameSizeAsEdited));
        }
    });
});

describe('#1609 recovery diagnostics', () => {
    it('retains an interrupted save and logs why settlement failed at a retained level', async () => {
        const { entry } = await openPdf();
        await crashDuringPublish(entry, await writeTemp('edited.pdf', EDITED));
        const id = entry.doc.id;
        await restart();
        const publication = store.getDocumentStore().publication;
        vi.spyOn(publication, 'settle').mockRejectedValue(new Error('EACCES injected settlement'));
        await store.collectStaleDocuments();
        expect(diagnosticLog.warn).toHaveBeenCalledWith('Kept an interrupted document save for later', {
            directory: 'documents',
            documentId: id,
            errorMessage: 'EACCES injected settlement',
        });
        const manifest = JSON.parse(await readFile(join(tempRoot, 'store', 'documents', id, 'manifest.json'), 'utf8'));
        expect(manifest.pendingPublish).toBeDefined();
    });
});

it('#1609 explains at undo time that opened bytes could not be retained, while Save still succeeds', async () => {
    const { pdf, entry } = await openPdf();
    const opened = store.documentRevisionToken(entry);
    await store.commitDocumentMutation(entry, opened, { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) }, 'write');
    const port = entry.doc.store.port;
    const copyIn = port.copyIn.bind(port);
    vi.spyOn(port, 'copyIn').mockImplementation((source, target) =>
        target.endsWith('/r1.pdf') ? Promise.reject(new Error('EACCES injected opened-byte retention')) : copyIn(source, target),
    );
    expect(await store.saveOpenDocument(entry, store.documentRevisionToken(entry))).toMatchObject({ status: 'saved' });
    expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
    await expect(store.restoreOpenDocumentRevision(entry, opened, store.documentRevisionToken(entry))).rejects.toThrow(
        /opened.*(?:retain|keep|available)|(?:retain|keep).*opened/iu,
    );
});

describe('pinned document revisions', () => {
    const APPENDED = new TextEncoder().encode('1 0 obj\n<< /Appended true >>\nendobj\n%%EOF\n');
    const REDONE = new TextEncoder().encode('1 0 obj\n<< /Other append >>\nendobj\n%%EOF\n');
    const pinsDirectory = () => join(tempRoot, 'pinned-revisions');
    const pinnedCopies = () =>
        readdir(pinsDirectory()).catch((error: unknown) => {
            if ((error as NodeJS.ErrnoException)?.code === 'ENOENT') {
                return [];
            }
            throw error;
        });
    const readPin = (ref: string, owner = 7) =>
        store.runWithWorkingCopyReadBacking(ref, (path) => readFile(path), { ownerWebContentsId: owner });
    const append = (entry: Awaited<ReturnType<typeof store.openDocumentFromFile>>, bytes: Uint8Array) =>
        store.appendToDocument(entry, async (_input, output) => fsPromises.appendFile(output, bytes), 'write');

    it.runIf(process.platform !== 'win32')('retains a pinned appearance source when the open file moves before an edit', async () => {
        const { pdf, entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, store.documentRevisionToken(entry), 7);
        await rename(pdf, join(tempRoot, 'moved.pdf'));
        await append(entry, APPENDED);
        expect(await readPin(pinned)).toEqual(Buffer.from(ORIGINAL));
        expect(await readAll(entry)).toEqual(new Uint8Array([...ORIGINAL, ...APPENDED]));
    });

    it('keeps the opened bytes when a Save replaces the PDF', async () => {
        const { pdf, entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);

        expect(
            await store.saveOpenDocument(entry, '1' as never, {
                commit: { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) },
            }),
        ).toMatchObject({ status: 'saved' });

        expect(await readFile(pdf)).toEqual(Buffer.from(EDITED));
        expect(await readPin(pinned)).toEqual(Buffer.from(ORIGINAL));
    });

    it('keeps a pinned revision whose file an undo cuts and a later append overwrites', async () => {
        const { entry } = await openPdf();
        await append(entry, APPENDED);
        const appendedToken = store.documentRevisionToken(entry);
        const pinned = await store.pinOpenDocumentRevision(entry.ref, appendedToken, 7);
        expect(await readdir(pinsDirectory())).toEqual([]);

        await store.restoreOpenDocumentRevision(entry, '1' as never, appendedToken);
        await append(entry, REDONE);

        expect(await readAll(entry)).toEqual(new Uint8Array([...ORIGINAL, ...REDONE]));
        expect(await readPin(pinned)).toEqual(Buffer.from([...ORIGINAL, ...APPENDED]));
    });

    it('marks a pin of a PDF another program changed unavailable without blocking the Save As that rescues the edits', async () => {
        const { pdf, entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        const replacement = await writeTemp('replacement.pdf', new TextEncoder().encode('%PDF-1.7\nchanged elsewhere\n%%EOF\n'));
        await rename(replacement, pdf);

        await expect(store.prepareDocumentAppend(entry, true)).resolves.toEqual(expect.any(String));

        expect(store.getPinnedRevisionStateForTests(pinned)).toBe('unavailable');
        await expect(readPin(pinned)).rejects.toMatchObject({ code: 'SOURCE_BACKING_UNAVAILABLE' });
        expect(await readdir(pinsDirectory())).toEqual([]);
    });

    it('lets only the window that pinned a revision read or release it, through a tab move', async () => {
        const { entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        await expect(store.pinOpenDocumentRevision(entry.ref, '1' as never, 8)).rejects.toThrow('not managed by this owner');
        const registration = store.grantWorkingCopyTransferAccess(entry.ref, 7, 9);
        expect(registration).not.toBe(false);

        await expect(readPin(pinned, 9)).rejects.toThrow('not managed by this owner');
        expect(await store.releasePinnedDocumentRevision(pinned, 9)).toBe(false);
        expect(await readPin(pinned, 7)).toEqual(Buffer.from(ORIGINAL));
        expect(await store.releasePinnedDocumentRevision(pinned, 7)).toBe(true);

        expect(existsSync(pinned)).toBe(false);
        await expect(readPin(pinned, 7)).rejects.toThrow('missing or was released');
        expect(store.commitWorkingCopyTransferAccess(entry.ref, 7, 9, registration as number)).toBe(true);
    });

    it.each([
        ['the document closes', (entry: Awaited<ReturnType<typeof store.openDocumentFromFile>>) => store.discardOpenDocument(entry)],
        ['its window goes away', () => store.releasePinnedDocumentRevisionsForSender(7)],
        ['the app quits', () => store.clearAllWorkingCopies()],
    ])('ends a pin and its copy when %s', async (_when, end) => {
        const { entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        await readPin(pinned);
        expect(existsSync(pinned)).toBe(true);

        await end(entry);

        expect(existsSync(pinned)).toBe(false);
        expect(store.getPinnedRevisionStateForTests(pinned)).toBeNull();
    });

    it('keeps a copy whose reader did not provably stop, even when the pin ended during the read, until the next start', async () => {
        const { entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);

        const reading = withContentReadLease(pinned, () =>
            store.runWithWorkingCopyReadBacking(
                pinned,
                async () => {
                    await store.releasePinnedDocumentRevision(pinned, 7);
                    throw markUnprovenNativeTermination(new Error('The reader outlived its kill'), 'its process group survived');
                },
                { ownerWebContentsId: 7 },
            ),
        );

        await expect(reading).rejects.toThrow('The reader outlived its kill');
        expect(store.getPinnedRevisionStateForTests(pinned)).toBeNull();
        expect(existsSync(pinned)).toBe(true);
        await restart();
        await store.collectStaleDocuments();
        expect(existsSync(pinned)).toBe(false);
    });

    it('records no pin for a window that went away while the pin was being made', async () => {
        const { pdf, entry } = await openPdf();
        const reached = gate();
        const held = gate();
        fileChecks.before = async (path) => {
            if (path !== pdf) {
                return;
            }
            reached.resolve();
            await held.promise;
        };
        const pinning = store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        await reached.promise;
        fileChecks.before = undefined;

        // What the window's end does (see `registerDocumentsSenderCleanup`).
        cancelMainOperationsForOwner(7, 'Renderer destroyed', 'destroyed');
        await store.releasePinnedDocumentRevisionsForSender(7);
        held.resolve();

        await expect(pinning).rejects.toThrow('Renderer destroyed');
        await store.commitDocumentMutation(
            entry,
            '1' as never,
            { kind: 'rewrite', source: await writeTemp('edited.pdf', EDITED) },
            'write',
        );
        expect(await pinnedCopies()).toEqual([]);
    });

    it('refuses to pin revision 1 when a Save built it from a PDF another program changed', async () => {
        const { pdf, entry } = await openPdf();
        await rename(await writeTemp('replacement.pdf', SAME_SIZE_OTHER), pdf);
        await store.prepareDocumentAppend(entry, true);
        await store.discardDocumentAppend(entry);
        expect(store.documentRevisionToken(entry)).toBe('1');

        await expect(store.pinOpenDocumentRevision(entry.ref, '1' as never, 7)).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
    });

    it('copies the PDF as opened even while its path names other bytes of the same size during the copy', async () => {
        const { pdf, entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        const other = await writeTemp('other.pdf', SAME_SIZE_OTHER);
        const aside = join(tempRoot, 'aside.pdf');
        let checks = 0;
        let swapBlockedOnWindows = false;
        // Another program points the path at other bytes right after the first check and back right before the last.
        // On Windows, the open read handle in `copyAdmittedFile` itself blocks renaming over the file (`EPERM`/`EBUSY`).
        fileChecks.after = async (path) => {
            if (path !== pdf || ++checks !== 1) {
                return;
            }
            await link(pdf, aside);
            try {
                await rename(other, pdf);
            } catch (error) {
                const code = (error as NodeJS.ErrnoException).code;
                if (process.platform === 'win32' && (code === 'EPERM' || code === 'EBUSY')) {
                    swapBlockedOnWindows = true;
                    await rm(aside, { force: true });
                    return;
                }
                throw error;
            }
        };
        fileChecks.before = async (path) => {
            if (path !== pdf || checks !== 1) {
                return;
            }
            checks += 1;
            if (!swapBlockedOnWindows) {
                await rename(aside, pdf);
            }
        };

        const read = await readPin(pinned);

        expect(checks).toBeGreaterThan(1);
        expect(read).toEqual(Buffer.from(ORIGINAL));
    });

    it('tells a Save that the PDF as opened is gone, as its own refusal, when a text box restores its original appearance', async () => {
        process.env.EVB_APP_STATE_DIR = tempRoot;
        const { pdf, entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        await rename(await writeTemp('replacement.pdf', SAME_SIZE_OTHER), pdf);
        const textBox = {
            stableKey: 'original-box',
            annotationId: '5 0 R',
            pageIndex: 0,
            text: 'Original',
            rect: [10, 40, 130, 70],
            rotation: 0,
            fontSize: 12,
            color: [0, 0, 0],
            originalAppearance: { sourceAnnotationId: '5 0 R' },
        };
        const mutations = normalizePdfNativeMutationSet({ originalAppearanceSource: pinned, textBoxes: [textBox] }, 'restore');

        const result = await handleNativePdfMutationsApplyToWorkingCopy({ senderId: 7 }, entry.ref, mutations, 'D:20261123000000Z', {
            expectedDocumentRevisionToken: '1' as never,
        });

        expect(result).toMatchObject({ applied: false, reason: 'source-unavailable' });
    });

    it('refuses generic validators and range reads on real-filesystem case spellings and symlink aliases of pinned-revisions', async () => {
        process.env.EVB_APP_STATE_DIR = tempRoot;
        resetPathValidatorCachesForTests();
        const appTempRoot = getAppTempDirPath();
        await store.setDocumentStoreRootForTests(join(appTempRoot, 'document-store'));
        const { entry } = await openPdf();
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        try {
            expect(await readPin(pinned)).toEqual(Buffer.from(ORIGINAL));

            const pinnedDir = dirname(pinned);
            const pinBaseRoot = dirname(pinnedDir);
            const regularSibling = join(appTempRoot, 'regular.pdf');
            await writeFile(regularSibling, ORIGINAL);
            expect(isAllowedReadPath(regularSibling)).toBe(true);
            expect(isAllowedWritePath(regularSibling)).toBe(true);
            await expect(resolveAllowedReadPath(regularSibling)).resolves.toBeTruthy();
            await expect(resolveAllowedWritePath(regularSibling)).resolves.toBe(regularSibling);

            const upperPinned = join(pinBaseRoot, 'PINNED-REVISIONS', basename(pinned));
            const upperNew = join(pinBaseRoot, 'PINNED-REVISIONS', 'new.pdf');
            const pinnedStat = await stat(pinned, { bigint: true });
            const upperStat = await stat(upperPinned, { bigint: true }).catch(() => null);
            if (upperStat) {
                expect(upperStat.dev).toBe(pinnedStat.dev);
                expect(upperStat.ino).toBe(pinnedStat.ino);
            }

            for (const candidate of [upperPinned, upperNew]) {
                expect(isAllowedReadPath(candidate)).toBe(false);
                expect(isAllowedWritePath(candidate)).toBe(false);
                await expect(resolveAllowedReadPath(candidate)).resolves.toBeNull();
                await expect(resolveAllowedWritePath(candidate)).resolves.toBeNull();
            }
            await expect(handleFileReadRange({ senderId: 8 }, upperPinned, 0, 8)).rejects.toThrow('reads only allowed');

            if (process.platform !== 'win32') {
                const aliasDir = join(pinBaseRoot, 'pin-alias-dir');
                await symlink(pinnedDir, aliasDir);
                for (const candidate of [join(aliasDir, basename(pinned)), join(aliasDir, 'new.pdf')]) {
                    expect(isAllowedReadPath(candidate)).toBe(false);
                    expect(isAllowedWritePath(candidate)).toBe(false);
                    await expect(resolveAllowedReadPath(candidate)).resolves.toBeNull();
                    await expect(resolveAllowedWritePath(candidate)).resolves.toBeNull();
                }
            }
        } finally {
            resetPathValidatorCachesForTests();
        }
    });

    it('blocks another window from opening, granting, reading, or saving over a materialized pin', async () => {
        process.env.EVB_APP_STATE_DIR = tempRoot;
        resetPathValidatorCachesForTests();
        const appTempRoot = getAppTempDirPath();
        await store.setDocumentStoreRootForTests(join(appTempRoot, 'document-store'));
        const { entry } = await openPdf(7);
        const pinned = await store.pinOpenDocumentRevision(entry.ref, '1' as never, 7);
        try {
            expect(await readPin(pinned, 7)).toEqual(Buffer.from(ORIGINAL));

            const { allowOpenPathForOwnerId: allowOpenPathById, requireOpenPath } =
                await import('@electron/file-access/openPathCapabilities');
            const { openInputPaths } = await import('@electron/features/documents/main/openInputPaths.service');
            const { resolveExistingReadableDocumentOrImagePath, resolveExistingReadablePdfPath } =
                await import('@electron/features/documents/main/documentFilePathResolution');
            const { isAllowedOriginalSavePath } = await import('@electron/file-access/isAllowedOriginalSavePath');
            const { savePdfAs } = await import('@electron/features/documents/main/documentSave.service');

            const candidates: string[] = [pinned];
            if (process.platform !== 'win32') {
                const outsideLink = join(tempRoot, 'window8-pin-open-link.pdf');
                await symlink(pinned, outsideLink);
                candidates.push(outsideLink);
            }

            for (const candidate of candidates) {
                expect(allowOpenPathById(candidate, 8)).toBeNull();
                expect(() => requireOpenPath(candidate, 8)).toThrow('Path not allowed');
                await expect(openInputPaths([candidate], {}, { id: 8, isDestroyed: () => false } as never)).rejects.toThrow();
                await expect(resolveExistingReadablePdfPath(candidate, 8)).rejects.toThrow('reads only allowed');
                await expect(resolveExistingReadableDocumentOrImagePath(candidate, 8)).rejects.toThrow('reads only allowed');
                expect(isAllowedOriginalSavePath(candidate)).toBe(false);
                await expect(
                    savePdfAs(
                        {
                            parentWindow: null,
                            sender: { id: 7 } as never,
                            senderId: 7,
                        },
                        entry.ref,
                        undefined,
                        async () => candidate,
                    ),
                ).rejects.toThrow('reserved application directory');
            }

            expect(await readFile(pinned)).toEqual(Buffer.from(ORIGINAL));
        } finally {
            resetPathValidatorCachesForTests();
        }
    });
});

describe('#1761 workspace checkpoint reload race and ghost-tab prevention', () => {
    function createFakeWebContents(id: number) {
        const emitter = new EventEmitter();
        return Object.assign(emitter, {
            id,
            isDestroyed: () => false,
        });
    }

    it('preserves an admitted sourceRef when main-frame navigation clears capabilities while saveWorkspaceCheckpoint is queued', async () => {
        const readerPdf = await writeTemp('reader.pdf', ORIGINAL);
        const outputPdf = await writeTemp('recovered — cleaned.pdf', EDITED);
        const sender = createFakeWebContents(176101);
        expect(allowOpenPath(readerPdf, sender as never)).toBeTruthy();
        expect(allowOpenPath(outputPdf, sender as never)).toBeTruthy();

        const paneId = requirePaneId('pane-1');
        const readerTabId = requireTabId('tab-reader');
        const outputTabId = requireTabId('tab-output');
        const baseCheckpoint: IWorkspaceCheckpoint = {
            version: 1,
            capturedAt: requireEpochMs(Date.now()),
            activePaneId: paneId,
            activeTabId: readerTabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [readerTabId], activeTabId: readerTabId }],
            tabs: [
                {
                    tabId: readerTabId,
                    paneId,
                    fileName: 'reader.pdf',
                    sourceRef: readerPdf as never,
                    workingCopyRef: null,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 4,
                    zoom: 1.25,
                    zoomMode: 'custom',
                },
            ],
        };
        const checkpointWithRecoveredOutput: IWorkspaceCheckpoint = {
            ...baseCheckpoint,
            capturedAt: requireEpochMs(Date.now() + 1),
            panes: [{ paneId, tabIds: [readerTabId, outputTabId], activeTabId: readerTabId }],
            tabs: [
                ...baseCheckpoint.tabs,
                {
                    tabId: outputTabId,
                    paneId,
                    fileName: 'recovered — cleaned.pdf',
                    sourceRef: outputPdf as never,
                    workingCopyRef: null,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: null,
                    zoom: null,
                    zoomMode: null,
                },
            ],
        };

        const docStore = store.getDocumentStore();
        const { port } = docStore;
        const firstWriteStarted = gate();
        const releaseFirstWrite = gate();
        let blockedOnce = false;
        docStore.port = {
            ...port,
            writeAtomic: async (path, bytes) => {
                if (!blockedOnce && path.startsWith('workspaces/')) {
                    blockedOnce = true;
                    firstWriteStarted.resolve();
                    await releaseFirstWrite.promise;
                }
                return port.writeAtomic(path, bytes);
            },
        };

        let firstSave: Promise<boolean> | undefined;
        let queuedSave: Promise<boolean> | undefined;
        try {
            firstSave = checkpoints.saveWorkspaceCheckpoint(baseCheckpoint, sender.id, sender as never);
            await firstWriteStarted.promise;

            // Reload 1 queues the checkpoint carrying the admitted background output tab.
            queuedSave = checkpoints.saveWorkspaceCheckpoint(checkpointWithRecoveredOutput, sender.id, sender as never);

            // Reload 2 begins before serialize() runs the queued save, clearing open-path grants.
            sender.emit('did-start-navigation', {}, 'http://localhost/', false, true);
            expect(() => requireOpenPath(outputPdf, sender as never)).toThrow('Path not allowed');

            releaseFirstWrite.resolve();
            expect(await firstSave).toBe(true);
            expect(await queuedSave).toBe(true);
        } finally {
            releaseFirstWrite.resolve();
            await Promise.allSettled([firstSave, queuedSave]);
            docStore.port = port;
        }

        const claimed = await checkpoints.claimWorkspaceCheckpoint(sender.id, sender as never);
        expect(claimed?.tabs).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    tabId: readerTabId,
                    fileName: 'reader.pdf',
                    sourceRef: readerPdf,
                    workingCopyRef: null,
                }),
                expect.objectContaining({
                    tabId: outputTabId,
                    fileName: 'recovered — cleaned.pdf',
                    sourceRef: outputPdf,
                    workingCopyRef: null,
                }),
            ]),
        );
    });

    it('sanitizes an unadmitted sourceless tab to an empty tab instead of persisting a ghost tab, while keeping admitted and working-copy tabs', async () => {
        const { pdf: ownedPdf, entry } = await openPdf(176102);
        const admittedPdf = await writeTemp('admitted.pdf', ORIGINAL);
        const unadmittedPdf = await writeTemp('unadmitted.pdf', EDITED);
        expect(allowOpenPathForOwnerId(admittedPdf, 176102)).toBeTruthy();

        const paneId = requirePaneId('pane-1');
        const admittedTabId = requireTabId('tab-admitted');
        const ghostCandidateTabId = requireTabId('tab-ghost');
        const workingCopyTabId = requireTabId('tab-working');
        const workingCopyUnadmittedSourceTabId = requireTabId('tab-working-unadmitted');
        const secondOwned = await store.openDocumentFromFile(await writeTemp('owned-2.pdf', ORIGINAL), { ownerWebContentsId: 176102 });

        const checkpoint: IWorkspaceCheckpoint = {
            version: 1,
            capturedAt: requireEpochMs(Date.now()),
            activePaneId: paneId,
            activeTabId: admittedTabId,
            layout: { type: 'leaf', paneId },
            panes: [
                {
                    paneId,
                    tabIds: [admittedTabId, ghostCandidateTabId, workingCopyTabId, workingCopyUnadmittedSourceTabId],
                    activeTabId: admittedTabId,
                },
            ],
            tabs: [
                {
                    tabId: admittedTabId,
                    paneId,
                    fileName: 'admitted.pdf',
                    sourceRef: admittedPdf as never,
                    workingCopyRef: null,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 2,
                    zoom: 1.5,
                    zoomMode: 'custom',
                },
                {
                    tabId: ghostCandidateTabId,
                    paneId,
                    fileName: 'unadmitted.pdf',
                    sourceRef: unadmittedPdf as never,
                    workingCopyRef: null,
                    isDirty: false,
                    isDjvu: true,
                    currentPage: 5,
                    zoom: 2,
                    zoomMode: 'custom',
                },
                {
                    tabId: workingCopyTabId,
                    paneId,
                    fileName: 'report.pdf',
                    sourceRef: ownedPdf as never,
                    workingCopyRef: entry.ref as never,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: 'fit-width',
                },
                {
                    tabId: workingCopyUnadmittedSourceTabId,
                    paneId,
                    fileName: 'owned-2.pdf',
                    sourceRef: unadmittedPdf as never,
                    workingCopyRef: secondOwned.ref as never,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 3,
                    zoom: 1.25,
                    zoomMode: 'custom',
                },
            ],
        };

        expect(await checkpoints.saveWorkspaceCheckpoint(checkpoint, 176102)).toBe(true);
        const claimed = await checkpoints.claimWorkspaceCheckpoint(176103);

        expect(claimed?.tabs.find((tab) => tab.tabId === admittedTabId)).toMatchObject({
            fileName: 'admitted.pdf',
            sourceRef: admittedPdf,
            workingCopyRef: null,
            currentPage: 2,
            zoom: 1.5,
            zoomMode: 'custom',
        });
        expect(claimed?.tabs.find((tab) => tab.tabId === ghostCandidateTabId)).toEqual({
            tabId: ghostCandidateTabId,
            paneId,
            fileName: null,
            sourceRef: null,
            workingCopyRef: null,
            isDirty: false,
            isDjvu: false,
            currentPage: null,
            zoom: null,
            zoomMode: null,
        });
        expect(claimed?.tabs.find((tab) => tab.tabId === workingCopyTabId)).toMatchObject({
            fileName: 'report.pdf',
            sourceRef: ownedPdf,
            workingCopyRef: entry.ref,
        });
        expect(claimed?.tabs.find((tab) => tab.tabId === workingCopyUnadmittedSourceTabId)).toMatchObject({
            fileName: 'owned-2.pdf',
            sourceRef: null,
            workingCopyRef: secondOwned.ref,
            currentPage: 3,
        });
    });
});

describe('workspace checkpoint owner lifecycle', () => {
    function createLifecycleWebContents(id: number) {
        let destroyed = false;
        const emitter = new EventEmitter();
        return Object.assign(emitter, {
            id,
            isDestroyed: () => destroyed,
            destroy: () => {
                destroyed = true;
                emitter.emit('destroyed');
            },
        });
    }

    function makeCheckpoint(options: {
        fileName: string;
        sourceRef: string | null;
        workingCopyRef?: string | null;
        isDirty?: boolean;
        capturedAt?: number;
    }): IWorkspaceCheckpoint {
        const paneId = requirePaneId('pane-1');
        const tabId = requireTabId('tab-1');
        return {
            version: 1,
            capturedAt: requireEpochMs(options.capturedAt ?? Date.now()),
            activePaneId: paneId,
            activeTabId: tabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
            tabs: [
                {
                    tabId,
                    paneId,
                    fileName: options.fileName,
                    sourceRef: options.sourceRef as never,
                    workingCopyRef: (options.workingCopyRef ?? null) as never,
                    isDirty: options.isDirty ?? false,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: 'fit-width',
                },
            ],
        };
    }

    it('clears owner state on destroyed so another window can recover and stale acknowledgements reject', async () => {
        const pdf = await writeTemp('owner-destroyed.pdf', ORIGINAL);
        const ownerA = createLifecycleWebContents(200101);
        const ownerB = createLifecycleWebContents(200102);
        expect(allowOpenPath(pdf, ownerA as never)).toBeTruthy();

        expect(
            await checkpoints.saveWorkspaceCheckpoint(
                makeCheckpoint({ fileName: 'owner-destroyed.pdf', sourceRef: pdf }),
                ownerA.id,
                ownerA as never,
            ),
        ).toBe(true);
        ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
        expect(await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).not.toBeNull();

        expect(await checkpoints.hasRecoverableWorkspaceCheckpoints(ownerB.id, ownerB as never)).toBe(false);
        expect(await checkpoints.claimWorkspaceCheckpoint(ownerB.id, ownerB as never)).toBeNull();

        ownerA.destroy();

        await expect(checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).rejects.toThrow('not owned by this renderer');
        expect(await checkpoints.hasRecoverableWorkspaceCheckpoints(ownerB.id, ownerB as never)).toBe(true);
        const claimed = await checkpoints.claimWorkspaceCheckpoint(ownerB.id, ownerB as never);
        expect(claimed?.tabs[0]).toMatchObject({ fileName: 'owner-destroyed.pdf', sourceRef: pdf });
        ownerB.destroy();
    });

    it('fences queued saves and concurrent claims when a closing window discards before destroyed, and rolls back if removal fails', async () => {
        const pdf = await writeTemp('close-fence.pdf', ORIGINAL);
        const ownerA = createLifecycleWebContents(200201);
        const ownerB = createLifecycleWebContents(200202);
        expect(allowOpenPath(pdf, ownerA as never)).toBeTruthy();
        const cp = makeCheckpoint({ fileName: 'close-fence.pdf', sourceRef: pdf });
        expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never)).toBe(true);

        const docStore = store.getDocumentStore();
        const { port } = docStore;
        const firstWriteStarted = gate();
        const releaseFirstWrite = gate();
        let blocked = false;
        docStore.port = {
            ...port,
            writeAtomic: async (path, bytes) => {
                if (!blocked && path.startsWith('workspaces/')) {
                    blocked = true;
                    firstWriteStarted.resolve();
                    await releaseFirstWrite.promise;
                }
                return port.writeAtomic(path, bytes);
            },
        };
        let inFlightSave: Promise<boolean> | undefined;
        let queuedSave: Promise<boolean> | undefined;
        let discardPromise: Promise<string> | undefined;
        let claimPromise: Promise<IWorkspaceCheckpoint | null> | undefined;
        try {
            inFlightSave = checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never);
            await firstWriteStarted.promise;
            queuedSave = checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never);
            discardPromise = checkpoints.discardWorkspaceCheckpoint(ownerA.id, ownerA as never);
            ownerA.destroy();
            claimPromise = checkpoints.claimWorkspaceCheckpoint(ownerB.id, ownerB as never);
            releaseFirstWrite.resolve();

            expect(await inFlightSave).toBe(true);
            expect(await queuedSave).toBe(false);
            expect(await discardPromise).toBeTruthy();
            expect(await claimPromise).toBeNull();
            expect(await port.list('workspaces')).toEqual([]);
        } finally {
            releaseFirstWrite.resolve();
            await Promise.allSettled([inFlightSave, queuedSave, discardPromise, claimPromise]);
            docStore.port = port;
        }

        // If checkpoint removal fails on close, rollback keeps recovery evidence claimable by another window.
        const ownerA2 = createLifecycleWebContents(200203);
        const ownerC = createLifecycleWebContents(200204);
        expect(allowOpenPath(pdf, ownerA2 as never)).toBeTruthy();
        expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerA2.id, ownerA2 as never)).toBe(true);
        docStore.port = {
            ...port,
            remove: (target) =>
                target.startsWith('workspaces/') ? Promise.reject(new Error('EACCES injected remove')) : port.remove(target),
        };
        try {
            const failedDiscard = checkpoints.discardWorkspaceCheckpoint(ownerA2.id, ownerA2 as never);
            ownerA2.destroy();
            await expect(failedDiscard).rejects.toThrow('EACCES injected remove');
        } finally {
            docStore.port = port;
        }
        const recovered = await checkpoints.claimWorkspaceCheckpoint(ownerC.id, ownerC as never);
        expect(recovered?.tabs[0]).toMatchObject({ fileName: 'close-fence.pdf', sourceRef: pdf });
        ownerB.destroy();
        ownerC.destroy();
    });

    it.each(['reopen', 'source-remove'] as const)(
        "aborts a mid-flight claim during %s when the claimant discards and preserves another window's dirty checkpoint",
        async (pauseStage) => {
            const ownerB = createLifecycleWebContents(pauseStage === 'reopen' ? 200401 : 200411);
            const ownerA = createLifecycleWebContents(pauseStage === 'reopen' ? 200402 : 200412);
            const ownerC = createLifecycleWebContents(pauseStage === 'reopen' ? 200403 : 200413);
            const { pdf, entry } = await openPdf(ownerB.id);
            await store.commitDocumentMutation(
                entry,
                '1' as never,
                { kind: 'rewrite', source: await writeTemp(`dirty-mid-claim-${pauseStage}.pdf`, EDITED) },
                'write',
            );
            const cp = makeCheckpoint({
                fileName: 'report.pdf',
                sourceRef: pdf,
                workingCopyRef: entry.ref,
                isDirty: true,
            });
            expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerB.id, ownerB as never)).toBe(true);
            ownerB.destroy();
            await restart();

            const docStore = store.getDocumentStore();
            const { port } = docStore;
            const pausedAtStage = gate();
            const releaseStage = gate();
            const manifestPath = `documents/${entry.doc.id}/manifest.json`;
            let pausedOnce = false;
            let reads = 0;
            docStore.port =
                pauseStage === 'reopen'
                    ? {
                          ...port,
                          read: async (path) => {
                              if (path === manifestPath) {
                                  reads += 1;
                                  // First read is holdsUnsavedWork; pause on reopenStoredDocument's read.
                                  if (!pausedOnce && reads >= 2) {
                                      pausedOnce = true;
                                      pausedAtStage.resolve();
                                      await releaseStage.promise;
                                  }
                              }
                              return port.read(path);
                          },
                      }
                    : {
                          ...port,
                          remove: async (target) => {
                              if (!pausedOnce && target.startsWith('workspaces/')) {
                                  pausedOnce = true;
                                  pausedAtStage.resolve();
                                  await releaseStage.promise;
                              }
                              return port.remove(target);
                          },
                      };
            let claimA: Promise<IWorkspaceCheckpoint | null> | undefined;
            let discardA: Promise<string> | undefined;
            try {
                claimA = checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never);
                await pausedAtStage.promise;
                discardA = checkpoints.discardWorkspaceCheckpoint(ownerA.id, ownerA as never);
                ownerA.destroy();
                releaseStage.resolve();

                expect(await claimA).toBeNull();
                await discardA;
                // Neither working copy nor bytes should be left owned by the closing window A.
                expect(store.getWorkingCopyBackingEntry(entry.ref, ownerA.id)).toBeNull();
                expect(await store.cleanupWorkingCopy(entry.ref, ownerA.id)).toBe(false);
            } finally {
                releaseStage.resolve();
                await Promise.allSettled([claimA, discardA]);
                docStore.port = port;
            }

            const recovered = await checkpoints.claimWorkspaceCheckpoint(ownerC.id, ownerC as never);
            expect(recovered?.tabs[0]).toMatchObject({ workingCopyRef: entry.ref, sourceRef: pdf, isDirty: true });
            expect(await readAll(store.requireOpenDocument(entry.ref, ownerC.id))).toEqual(EDITED);
            ownerC.destroy();
        },
    );

    it('enforces single-claim per load, reload re-claim, mid-claim reload, and discard/resume token validation', async () => {
        const pdf = await writeTemp('reclaim-lifecycle.pdf', ORIGINAL);
        const ownerA = createLifecycleWebContents(200501);
        expect(allowOpenPath(pdf, ownerA as never)).toBeTruthy();
        const cp = makeCheckpoint({ fileName: 'reclaim-lifecycle.pdf', sourceRef: pdf });

        expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never)).toBe(true);
        ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
        expect(await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).not.toBeNull();
        // Already claimed in current load.
        expect(await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).toBeNull();
        expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).toBe(true);
        // Clean checkpoint was removed on acknowledge; second acknowledge in the same load stays valid and returns false.
        expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).toBe(false);

        // Reload resets claim state so stale acknowledge rejects and a saved checkpoint can be re-claimed.
        expect(allowOpenPath(pdf, ownerA as never)).toBeTruthy();
        expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never)).toBe(true);
        ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
        await expect(checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).rejects.toThrow('not owned by this renderer');
        expect(await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).not.toBeNull();

        // Discard token supersedes earlier tokens and resumes cleanly.
        const token1 = await checkpoints.discardWorkspaceCheckpoint(ownerA.id, ownerA as never);
        const token2 = await checkpoints.discardWorkspaceCheckpoint(ownerA.id, ownerA as never);
        expect(() => checkpoints.resumeWorkspaceCheckpoint(ownerA.id, token1, ownerA as never)).toThrow('stale or invalid');
        checkpoints.resumeWorkspaceCheckpoint(ownerA.id, token2, ownerA as never);
        expect(() => checkpoints.resumeWorkspaceCheckpoint(ownerA.id, token2, ownerA as never)).toThrow('stale or invalid');

        // A main-frame navigation arriving while claimWorkspaceCheckpoint is reading or writing does not block the reloaded page from re-claiming.
        for (const pauseOn of ['read', 'write'] as const) {
            expect(allowOpenPath(pdf, ownerA as never)).toBeTruthy();
            expect(await checkpoints.saveWorkspaceCheckpoint(cp, ownerA.id, ownerA as never)).toBe(true);
            ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
            const docStore = store.getDocumentStore();
            const { port } = docStore;
            const reached = gate();
            const release = gate();
            let paused = false;
            docStore.port =
                pauseOn === 'read'
                    ? {
                          ...port,
                          list: async (path) => {
                              if (!paused && path === 'workspaces') {
                                  paused = true;
                                  reached.resolve();
                                  await release.promise;
                              }
                              return port.list(path);
                          },
                      }
                    : {
                          ...port,
                          writeAtomic: async (path, bytes) => {
                              if (!paused && path.startsWith('workspaces/')) {
                                  paused = true;
                                  reached.resolve();
                                  await release.promise;
                              }
                              return port.writeAtomic(path, bytes);
                          },
                      };
            let firstClaim: Promise<IWorkspaceCheckpoint | null> | undefined;
            try {
                firstClaim = checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never);
                await reached.promise;
                ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
                release.resolve();
                expect(await firstClaim).not.toBeNull();
            } finally {
                release.resolve();
                await Promise.allSettled([firstClaim]);
                docStore.port = port;
            }
            expect(await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).not.toBeNull();
            expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).toBe(true);
        }
        ownerA.destroy();
    });

    it("restores a claimant's prior checkpoint on source-removal failure, rolls back failed mid-read discard to live, and releases working copies on tab-claim error", async () => {
        // 1. Live window claiming a newer orphan restores its own prior checkpoint when removing the orphan fails.
        const ownPdf = await writeTemp('own-layout.pdf', ORIGINAL);
        const orphanPdf = await writeTemp('orphan-layout.pdf', EDITED);
        const ownerA = createLifecycleWebContents(200601);
        const ownerB = createLifecycleWebContents(200602);
        expect(allowOpenPath(ownPdf, ownerA as never)).toBeTruthy();
        expect(allowOpenPath(orphanPdf, ownerB as never)).toBeTruthy();
        const now = Date.now();
        expect(
            await checkpoints.saveWorkspaceCheckpoint(
                makeCheckpoint({ fileName: 'own-layout.pdf', sourceRef: ownPdf, capturedAt: now }),
                ownerA.id,
                ownerA as never,
            ),
        ).toBe(true);
        expect(
            await checkpoints.saveWorkspaceCheckpoint(
                makeCheckpoint({ fileName: 'orphan-layout.pdf', sourceRef: orphanPdf, capturedAt: now + 100 }),
                ownerB.id,
                ownerB as never,
            ),
        ).toBe(true);
        ownerB.destroy();

        const docStore = store.getDocumentStore();
        const { port } = docStore;
        const removeSpy = vi.spyOn(port, 'remove').mockRejectedValueOnce(new Error('EACCES remove orphan'));
        await expect(checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never)).rejects.toThrow('EACCES remove orphan');
        removeSpy.mockRestore();

        // Both the orphan and ownerA's prior layout survive intact.
        const ownerC = createLifecycleWebContents(200603);
        const claimedOrphan = await checkpoints.claimWorkspaceCheckpoint(ownerC.id, ownerC as never);
        expect(claimedOrphan?.tabs[0]).toMatchObject({ fileName: 'orphan-layout.pdf', sourceRef: orphanPdf });
        ownerA.emit('did-start-navigation', {}, 'http://localhost/', false, true);
        const claimedOwn = await checkpoints.claimWorkspaceCheckpoint(ownerA.id, ownerA as never);
        expect(claimedOwn?.tabs[0]).toMatchObject({ fileName: 'own-layout.pdf', sourceRef: ownPdf });
        expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerA.id, ownerA as never)).toBe(true);
        expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerC.id, ownerC as never)).toBe(true);
        ownerA.destroy();
        ownerC.destroy();

        // 2. A discard that starts while an initial claim is paused on read and then fails rolls back to live (not claimed).
        const ownerD = createLifecycleWebContents(200604);
        expect(allowOpenPath(ownPdf, ownerD as never)).toBeTruthy();
        expect(
            await checkpoints.saveWorkspaceCheckpoint(
                makeCheckpoint({ fileName: 'own-layout.pdf', sourceRef: ownPdf }),
                ownerD.id,
                ownerD as never,
            ),
        ).toBe(true);
        ownerD.emit('did-start-navigation', {}, 'http://localhost/', false, true);
        const listReached = gate();
        const releaseList = gate();
        let paused = false;
        docStore.port = {
            ...port,
            list: async (path) => {
                if (!paused && path === 'workspaces') {
                    paused = true;
                    listReached.resolve();
                    await releaseList.promise;
                }
                return port.list(path);
            },
            remove: (target) => (target.startsWith('workspaces/') ? Promise.reject(new Error('EACCES discard')) : port.remove(target)),
        };
        let pausedClaim: Promise<IWorkspaceCheckpoint | null> | undefined;
        let failedDiscard: Promise<string> | undefined;
        try {
            pausedClaim = checkpoints.claimWorkspaceCheckpoint(ownerD.id, ownerD as never);
            await listReached.promise;
            failedDiscard = checkpoints.discardWorkspaceCheckpoint(ownerD.id, ownerD as never);
            releaseList.resolve();
            expect(await pausedClaim).toBeNull();
            await expect(failedDiscard).rejects.toThrow('EACCES discard');
        } finally {
            releaseList.resolve();
            await Promise.allSettled([pausedClaim, failedDiscard]);
            docStore.port = port;
        }
        await expect(checkpoints.acknowledgeWorkspaceCheckpoint(ownerD.id, ownerD as never)).rejects.toThrow('not owned by this renderer');
        const retried = await checkpoints.claimWorkspaceCheckpoint(ownerD.id, ownerD as never);
        expect(retried?.tabs[0]).toMatchObject({ fileName: 'own-layout.pdf', sourceRef: ownPdf });
        expect(await checkpoints.acknowledgeWorkspaceCheckpoint(ownerD.id, ownerD as never)).toBe(true);
        ownerD.destroy();

        // 3. A multi-tab claim error waits for slower sibling reopens before rolling back all working copies.
        const ownerE = createLifecycleWebContents(200605);
        const ownerF = createLifecycleWebContents(200606);
        const ownerG = createLifecycleWebContents(200607);
        const { pdf: dirtyPdf1, entry: dirtyEntry1 } = await openPdf(ownerE.id);
        const dirtyPdf2 = await writeTemp('second-dirty.pdf', ORIGINAL);
        const dirtyEntry2 = await store.openDocumentFromFile(dirtyPdf2, { ownerWebContentsId: ownerE.id });
        await store.commitDocumentMutation(
            dirtyEntry1,
            '1' as never,
            { kind: 'rewrite', source: await writeTemp('tab-error-1.pdf', EDITED) },
            'write',
        );
        await store.commitDocumentMutation(
            dirtyEntry2,
            '1' as never,
            { kind: 'rewrite', source: await writeTemp('tab-error-2.pdf', EDITED) },
            'write',
        );
        const paneId = requirePaneId('pane-1');
        const tab1Id = requireTabId('tab-1');
        const tab2Id = requireTabId('tab-2');
        expect(
            await checkpoints.saveWorkspaceCheckpoint(
                {
                    version: 1,
                    capturedAt: requireEpochMs(Date.now()),
                    activePaneId: paneId,
                    activeTabId: tab1Id,
                    layout: { type: 'leaf', paneId },
                    panes: [{ paneId, tabIds: [tab1Id, tab2Id], activeTabId: tab1Id }],
                    tabs: [
                        {
                            tabId: tab1Id,
                            paneId,
                            fileName: 'report.pdf',
                            sourceRef: dirtyPdf1 as never,
                            workingCopyRef: dirtyEntry1.ref as never,
                            isDirty: true,
                            isDjvu: false,
                            currentPage: 1,
                            zoom: 1,
                            zoomMode: 'fit-width',
                        },
                        {
                            tabId: tab2Id,
                            paneId,
                            fileName: 'second-dirty.pdf',
                            sourceRef: dirtyPdf2 as never,
                            workingCopyRef: dirtyEntry2.ref as never,
                            isDirty: true,
                            isDjvu: false,
                            currentPage: 1,
                            zoom: 1,
                            zoomMode: 'fit-width',
                        },
                    ],
                },
                ownerE.id,
                ownerE as never,
            ),
        ).toBe(true);
        ownerE.destroy();
        await restart();
        await store.collectStaleDocuments();

        const reopenStore = store.getDocumentStore();
        const realPort = reopenStore.port;
        const slowManifest = `documents/${dirtyEntry2.doc.id}/manifest.json`;
        const slowReached = gate();
        const releaseSlow = gate();
        let slowReads = 0;
        reopenStore.port = {
            ...realPort,
            read: async (path) => {
                if (path === slowManifest && ++slowReads === 2) {
                    slowReached.resolve();
                    await releaseSlow.promise;
                }
                return realPort.read(path);
            },
        };
        const noticesModule = await import('@electron/file-access/keptOriginalNotices');
        const noticeSpy = vi.spyOn(noticesModule, 'findKeptOriginal').mockImplementationOnce(async () => {
            await slowReached.promise;
            setTimeout(() => releaseSlow.resolve(), 10);
            throw new Error('EIO kept-original lookup');
        });
        try {
            await expect(checkpoints.claimWorkspaceCheckpoint(ownerF.id, ownerF as never)).rejects.toThrow('EIO kept-original lookup');
        } finally {
            releaseSlow.resolve();
            noticeSpy.mockRestore();
            reopenStore.port = realPort;
        }
        expect(store.getWorkingCopyBackingEntry(dirtyEntry1.ref, ownerF.id)).toBeNull();
        expect(store.getWorkingCopyBackingEntry(dirtyEntry2.ref, ownerF.id)).toBeNull();
        expect(await store.cleanupWorkingCopy(dirtyEntry1.ref, ownerF.id)).toBe(false);
        expect(await store.cleanupWorkingCopy(dirtyEntry2.ref, ownerF.id)).toBe(false);
        ownerF.destroy();

        const recoveredAfterTabError = await checkpoints.claimWorkspaceCheckpoint(ownerG.id, ownerG as never);
        expect(recoveredAfterTabError?.tabs).toEqual(
            expect.arrayContaining([
                expect.objectContaining({ workingCopyRef: dirtyEntry1.ref, sourceRef: dirtyPdf1, isDirty: true }),
                expect.objectContaining({ workingCopyRef: dirtyEntry2.ref, sourceRef: dirtyPdf2, isDirty: true }),
            ]),
        );
        expect(await readAll(store.requireOpenDocument(dirtyEntry1.ref, ownerG.id))).toEqual(EDITED);
        expect(await readAll(store.requireOpenDocument(dirtyEntry2.ref, ownerG.id))).toEqual(EDITED);
        ownerG.destroy();
    });

    it('restores the adopted Save As destination on restart when Save As wrote copy.pdf but manifest acknowledgement failed', async () => {
        const originalPdf = await writeTemp('restart-saveas-original.pdf', ORIGINAL);
        const copyPdf = join(tempRoot, 'restart-saveas-copy.pdf');
        const editedSrc = await writeTemp('restart-saveas-edited.pdf', EDITED);

        const ownerA = createLifecycleWebContents(200901);
        const ownerB = createLifecycleWebContents(200902);
        const entry = await store.openDocumentFromFile(originalPdf, { ownerWebContentsId: ownerA.id });
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedSrc }, 'write');

        await checkpoints.saveWorkspaceCheckpoint(
            makeCheckpoint({
                fileName: 'restart-saveas-original.pdf',
                sourceRef: originalPdf,
                workingCopyRef: entry.ref,
                isDirty: true,
            }),
            ownerA.id,
            ownerA as never,
        );

        const docStore = store.getDocumentStore();
        const realWriteAtomic = docStore.port.writeAtomic.bind(docStore.port);
        let sawStagedPending = false;
        let injected = false;
        vi.spyOn(docStore.port, 'writeAtomic').mockImplementation(async (target, bytes) => {
            if (target.endsWith('manifest.json')) {
                const parsed = JSON.parse(new TextDecoder().decode(bytes)) as { pendingPublish?: { witness?: string } };
                if (parsed.pendingPublish?.witness !== undefined) {
                    sawStagedPending = true;
                } else if (sawStagedPending && !injected) {
                    injected = true;
                    throw new Error('ENOSPC: Save As manifest ack failed');
                }
            }
            return realWriteAtomic(target, bytes);
        });

        await expect(store.saveOpenDocument(entry, store.documentRevisionToken(entry), { saveAs: copyPdf })).rejects.toThrow('ENOSPC');
        expect(injected).toBe(true);
        expect(await readFile(copyPdf)).toEqual(Buffer.from(EDITED));
        vi.restoreAllMocks();

        // Simulate immediate restart: close open handles, reset store state on the same root, and claim checkpoint.
        ownerA.destroy();
        await restart();

        const claimed = await checkpoints.claimWorkspaceCheckpoint(ownerB.id, ownerB as never);
        expect(claimed?.tabs[0]).toMatchObject({
            isDirty: false,
            workingCopyRef: null,
            sourceRef: copyPdf,
            fileName: 'restart-saveas-copy.pdf',
        });
        ownerB.destroy();
    });
});

describe('read-only source Save As and read-only destination Save refusal (T3)', () => {
    const canEnforceReadOnly = process.getuid?.() !== 0;

    it.runIf(canEnforceReadOnly)(
        'Save As from a 0444 source succeeds into an absent writable destination, keeps the source 0444, and adopts a writable working copy',
        async () => {
            const source = await writeTemp('readonly-source.pdf', ORIGINAL);
            const destination = join(tempRoot, 'saved-copy.pdf');
            await chmod(source, 0o444);
            const sourceBefore = await stat(source, { bigint: true });
            try {
                const entry = await store.openDocumentFromFile(source, { ownerWebContentsId: 7 });
                const saved = await store.saveOpenDocument(entry, store.documentRevisionToken(entry), { saveAs: destination });
                expect(saved).toMatchObject({ status: 'saved' });
                expect(await readFile(destination)).toEqual(Buffer.from(ORIGINAL));
                expect(entry.originalPath).toBe(destination);
                expect(entry.doc.state().destination).toBe(destination);

                const workingPath = await store.requireDocumentFile(entry);
                const sourceAfter = await stat(source, { bigint: true });
                expect(await readFile(source)).toEqual(Buffer.from(ORIGINAL));
                expect(sourceAfter.ino).toBe(sourceBefore.ino);
                if (process.platform !== 'win32') {
                    const workingStat = await stat(workingPath, { bigint: true });
                    expect(Number(sourceAfter.mode & 0o777n)).toBe(0o444);
                    expect(workingStat.ino).not.toBe(sourceBefore.ino);
                    expect(Number(workingStat.mode & 0o600n)).toBe(0o600);
                }

                // Adopted working copy stays writable for subsequent in-place edits and ordinary Save.
                const suffix = new TextEncoder().encode('%appended-after-save-as\n');
                await store.appendToDocument(entry, async (_input, output) => appendFile(output, suffix), 'write');
                const savedAgain = await store.saveOpenDocument(entry, store.documentRevisionToken(entry));
                expect(savedAgain).toMatchObject({ status: 'saved' });
                const expectedFinal = new Uint8Array([...ORIGINAL, ...suffix]);
                expect(await readFile(destination)).toEqual(Buffer.from(expectedFinal));
                expect(await readFile(source)).toEqual(Buffer.from(ORIGINAL));
                if (process.platform !== 'win32') {
                    expect((await stat(source)).mode & 0o777).toBe(0o444);
                }
            } finally {
                await chmod(source, 0o600).catch(() => undefined);
            }
        },
    );

    it.runIf(canEnforceReadOnly).each(['before-open', 'after-open'] as const)(
        'refuses dirty regular Save to a 0444 original in a writable directory (%s) with externalWriteCommitted=false and lets Save As rescue edits',
        async (whenReadOnly) => {
            const source = await writeTemp(`readonly-${whenReadOnly}.pdf`, ORIGINAL);
            const rescued = join(tempRoot, `rescued-${whenReadOnly}.pdf`);
            if (whenReadOnly === 'before-open') {
                await chmod(source, 0o444);
            }
            const sourceBefore = await stat(source, { bigint: true });
            try {
                const entry = await store.openDocumentFromFile(source, { ownerWebContentsId: 7 });
                const suffix = new TextEncoder().encode('%dirty-edit\n');
                await store.appendToDocument(entry, async (_input, output) => appendFile(output, suffix), 'write');
                const expectedEdited = new Uint8Array([...ORIGINAL, ...suffix]);
                if (whenReadOnly === 'after-open') {
                    await chmod(source, 0o444);
                }

                let caught: unknown;
                try {
                    await store.saveOpenDocument(entry, store.documentRevisionToken(entry));
                } catch (error) {
                    caught = error;
                }
                expect(caught).toBeInstanceOf(SavePublicationError);
                const publicationError = caught as InstanceType<typeof SavePublicationError>;
                expect(publicationError.externalWriteCommitted).toBe(false);
                expect(publicationError.code).toMatch(/^(?:EACCES|EPERM)$/u);
                const explained = await explainWriteRefusal(publicationError.cause, source);
                expect((explained as Error).message).toMatch(/^The PDF is read-only or locked:/u);

                // Original is completely untouched, no sibling temps remain, and private edits stay dirty.
                const sourceAfter = await stat(source, { bigint: true });
                expect(await readFile(source)).toEqual(Buffer.from(ORIGINAL));
                expect(sourceAfter.ino).toBe(sourceBefore.ino);
                if (process.platform !== 'win32') {
                    expect(Number(sourceAfter.mode & 0o777n)).toBe(0o444);
                }
                expect((await readdir(tempRoot)).filter((name) => name.startsWith('.'))).toEqual([]);
                expect(entry.doc.state().dirty).toBe(true);
                expect(await readAll(entry)).toEqual(expectedEdited);

                // Subsequent Save As to a writable path rescues the edits cleanly.
                const saveAsResult = await store.saveOpenDocument(entry, store.documentRevisionToken(entry), { saveAs: rescued });
                expect(saveAsResult).toMatchObject({ status: 'saved' });
                expect(await readFile(rescued)).toEqual(Buffer.from(expectedEdited));
                expect(await readFile(source)).toEqual(Buffer.from(ORIGINAL));
            } finally {
                await chmod(source, 0o600).catch(() => undefined);
            }
        },
    );
});

describe('#2154 startup document-store single-pass settlement and off-critical-path reclamation', () => {
    it('reads populated store manifests once, settles interrupted saves ahead of open, and keeps stale-directory rm off the open critical path', async () => {
        const stalePdf1 = await writeTemp('stale-1.pdf', ORIGINAL);
        const stalePdf2 = await writeTemp('stale-2.pdf', ORIGINAL);
        const interruptedPdf = await writeTemp('interrupted.pdf', ORIGINAL);
        const freshPdf = await writeTemp('fresh-open.pdf', ORIGINAL);

        const stale1 = await store.openDocumentFromFile(stalePdf1, { ownerWebContentsId: 7 });
        const stale2 = await store.openDocumentFromFile(stalePdf2, { ownerWebContentsId: 7 });
        const interrupted = await store.openDocumentFromFile(interruptedPdf, { ownerWebContentsId: 7 });
        const stagedCopy = await crashDuringPublish(interrupted, await writeTemp('interrupted-edited.pdf', EDITED));
        // Simulate a crashed save that moved the PDF aside before installing the staged copy.
        await rename(interruptedPdf, displaced(interruptedPdf));
        const stale1Id = stale1.doc.id;
        const stale2Id = stale2.doc.id;
        const interruptedId = interrupted.doc.id;
        await restart();

        const docStore = store.getDocumentStore();
        const realPort = docStore.port;
        const manifestReadCounts = new Map<string, number>();
        const listCounts = new Map<string, number>();
        const removedTargets: string[] = [];
        docStore.port = {
            ...realPort,
            list: async (dir) => {
                listCounts.set(dir, (listCounts.get(dir) ?? 0) + 1);
                return realPort.list(dir);
            },
            read: async (path) => {
                if (path.endsWith('/manifest.json')) {
                    manifestReadCounts.set(path, (manifestReadCounts.get(path) ?? 0) + 1);
                }
                return realPort.read(path);
            },
            remove: async (target) => {
                removedTargets.push(target);
                return realPort.remove(target);
            },
        };

        // Foreground open must settle the interrupted save, read each untouched manifest only once,
        // list documents/ and workspaces/ only once, and NOT block on deleting stale directories.
        const freshEntry = await store.openDocumentFromFile(freshPdf, { ownerWebContentsId: 9 });
        expect(await readFile(interruptedPdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(displaced(interruptedPdf))).toBe(false);
        expect(existsSync(stagedCopy)).toBe(false);
        expect(listCounts.get('documents')).toBe(1);
        expect(listCounts.get('workspaces')).toBe(1);
        expect(manifestReadCounts.get(`documents/${stale1Id}/manifest.json`)).toBe(1);
        expect(manifestReadCounts.get(`documents/${stale2Id}/manifest.json`)).toBe(1);
        expect(removedTargets.filter((target) => target === `documents/${stale1Id}` || target === `documents/${stale2Id}`)).toEqual([]);
        expect(existsSync(dirname(stale1.ref))).toBe(true);
        expect(existsSync(dirname(stale2.ref))).toBe(true);

        // Background reclamation reuses the single-pass discovery (zero extra manifest reads)
        // and removes only the proven-safe stale directories, preserving the newly opened document.
        const removedCount = await store.collectStaleDocuments();
        expect(removedCount).toBe(2);
        expect(manifestReadCounts.get(`documents/${stale1Id}/manifest.json`)).toBe(1);
        expect(manifestReadCounts.get(`documents/${stale2Id}/manifest.json`)).toBe(1);
        expect(existsSync(dirname(stale1.ref))).toBe(false);
        expect(existsSync(dirname(stale2.ref))).toBe(false);
        expect(existsSync(dirname(interrupted.ref))).toBe(true);
        expect(existsSync(dirname(freshEntry.ref))).toBe(true);

        const reopenedInterrupted = await store.reopenStoredDocument(interruptedId, { ownerWebContentsId: 9 });
        expect(reopenedInterrupted.doc.state().dirty).toBe(true);
        expect(await readAll(reopenedInterrupted)).toEqual(EDITED);
    });

    it('admits unrelated foreground opens while stale-directory rm is paused and honors per-directory holds', async () => {
        const stalePdfA = await writeTemp('slow-rm-a.pdf', ORIGINAL);
        const stalePdfB = await writeTemp('slow-rm-b.pdf', ORIGINAL);
        const foregroundPdf = await writeTemp('foreground-fast.pdf', ORIGINAL);

        const staleA = await store.openDocumentFromFile(stalePdfA, { ownerWebContentsId: 7 });
        const staleB = await store.openDocumentFromFile(stalePdfB, { ownerWebContentsId: 7 });
        const staleById = new Map([
            [staleA.doc.id, staleA],
            [staleB.doc.id, staleB],
        ]);
        await restart();

        const docStore = store.getDocumentStore();
        const realPort = docStore.port;
        const firstRmStarted = gate();
        const releaseFirstRm = gate();
        const startedRemovals: string[] = [];
        let pausedId: string | null = null;
        docStore.port = {
            ...realPort,
            remove: async (target) => {
                startedRemovals.push(target);
                if (pausedId === null && target.startsWith('documents/')) {
                    const candidateId = target.slice('documents/'.length);
                    if (staleById.has(candidateId)) {
                        pausedId = candidateId;
                        firstRmStarted.resolve();
                        await releaseFirstRm.promise;
                    }
                }
                return realPort.remove(target);
            },
        };

        try {
            const collecting = store.collectStaleDocuments();
            await firstRmStarted.promise;
            expect(pausedId).not.toBeNull();
            const remainingId = [...staleById.keys()].find((id) => id !== pausedId)!;
            const pausedEntry = staleById.get(pausedId!)!;
            const remainingEntry = staleById.get(remainingId)!;

            // While pausedId is mid-rm, an unrelated foreground open completes immediately without waiting,
            // and reopening remainingId claims it before reclamation reaches it so reclamation preserves it!
            const foregroundEntry = await store.openDocumentFromFile(foregroundPdf, { ownerWebContentsId: 9 });
            expect(existsSync(dirname(foregroundEntry.ref))).toBe(true);

            const reopenedRemaining = await store.reopenStoredDocument(remainingId, { ownerWebContentsId: 9 });
            expect(reopenedRemaining.doc.id).toBe(remainingId);

            // Attempting to reopen pausedId waits on pausedId's per-directory hold rather than racing rm.
            let pausedOutcome: 'pending' | 'resolved' | 'rejected' = 'pending';
            const reopenPaused = store.reopenStoredDocument(pausedId!, { ownerWebContentsId: 9 }).then(
                () => {
                    pausedOutcome = 'resolved';
                },
                () => {
                    pausedOutcome = 'rejected';
                },
            );
            await new Promise((resolve) => setImmediate(resolve));
            expect(pausedOutcome).toBe('pending');

            releaseFirstRm.resolve();
            expect(await collecting).toBe(1);
            await reopenPaused;
            expect(pausedOutcome).toBe('rejected');
            expect(existsSync(dirname(pausedEntry.ref))).toBe(false);
            expect(existsSync(dirname(remainingEntry.ref))).toBe(true);
            expect(startedRemovals).not.toContain(`documents/${remainingId}`);
        } finally {
            releaseFirstRm.resolve();
        }
    });

    it('still settles interrupted saves when listing workspaces fails with EBUSY and keeps unverified directories intact', async () => {
        const interruptedPdf = await writeTemp('ebusy-interrupted.pdf', ORIGINAL);
        const stalePdf = await writeTemp('ebusy-stale.pdf', ORIGINAL);
        const freshPdf = await writeTemp('ebusy-fresh.pdf', ORIGINAL);

        const interrupted = await store.openDocumentFromFile(interruptedPdf, { ownerWebContentsId: 7 });
        const stagedCopy = await crashDuringPublish(interrupted, await writeTemp('ebusy-interrupted-edited.pdf', EDITED));
        await rename(interruptedPdf, displaced(interruptedPdf));

        const stale = await store.openDocumentFromFile(stalePdf, { ownerWebContentsId: 7 });
        await restart();

        const docStore = store.getDocumentStore();
        const realPort = docStore.port;
        docStore.port = {
            ...realPort,
            list: async (dir) => {
                if (dir === 'workspaces') {
                    throw Object.assign(new Error('EBUSY'), { code: 'EBUSY' });
                }
                return realPort.list(dir);
            },
        };

        await store.openDocumentFromFile(freshPdf, { ownerWebContentsId: 9 });
        // Interrupted save MUST have been settled despite workspaces EBUSY.
        expect(await readFile(interruptedPdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(displaced(interruptedPdf))).toBe(false);
        expect(existsSync(stagedCopy)).toBe(false);
        // Reclamation MUST NOT delete stale directories when checkpoint references were unreadable.
        expect(await store.collectStaleDocuments()).toBe(0);
        expect(existsSync(dirname(stale.ref))).toBe(true);
    });

    it('reuses single-pass startup discovery across claimWorkspaceCheckpoint, openDocumentFromFile, and collectStaleDocuments', async () => {
        const stalePdf = await writeTemp('startup-claim-stale.pdf', ORIGINAL);
        const interruptedPdf = await writeTemp('startup-claim-interrupted.pdf', ORIGINAL);
        const freshPdf = await writeTemp('startup-claim-fresh.pdf', ORIGINAL);

        const stale = await store.openDocumentFromFile(stalePdf, { ownerWebContentsId: 7 });
        const staleId = stale.doc.id;

        const interrupted = await store.openDocumentFromFile(interruptedPdf, { ownerWebContentsId: 7 });
        const interruptedId = interrupted.doc.id;
        const stagedCopy = await crashDuringPublish(interrupted, await writeTemp('startup-claim-interrupted-edited.pdf', EDITED));
        await rename(interruptedPdf, displaced(interruptedPdf));

        const unshownDirty = await store.createDocumentFromSource(new TextEncoder().encode('UNSHOWN'), {
            ext: 'pdf',
            ownerWebContentsId: 7,
        });
        const unshownDirtyId = unshownDirty.doc.id;
        await unshownDirty.doc.setDrafts(1, { note: 'recover once' });

        await restart();

        const docStore = store.getDocumentStore();
        const realPort = docStore.port;
        const listCounts = new Map<string, number>();
        const manifestReadCounts = new Map<string, number>();
        docStore.port = {
            ...realPort,
            list: async (dir) => {
                listCounts.set(dir, (listCounts.get(dir) ?? 0) + 1);
                return realPort.list(dir);
            },
            read: async (path) => {
                if (path.endsWith('/manifest.json')) {
                    manifestReadCounts.set(path, (manifestReadCounts.get(path) ?? 0) + 1);
                }
                return realPort.read(path);
            },
        };

        // Normal startup sequence: claimWorkspaceCheckpoint first, then foreground open, then background stale GC.
        const claimed = await checkpoints.claimWorkspaceCheckpoint(9);
        expect(claimed?.tabs.map((tab) => tab.workingCopyRef)).toEqual(expect.arrayContaining([interrupted.ref, unshownDirty.ref]));
        expect(await readFile(interruptedPdf)).toEqual(Buffer.from(ORIGINAL));
        expect(existsSync(stagedCopy)).toBe(false);

        const freshEntry = await store.openDocumentFromFile(freshPdf, { ownerWebContentsId: 9 });
        expect(existsSync(dirname(freshEntry.ref))).toBe(true);

        // Workspaces and documents directories were each listed once during startup discovery,
        // and the untouched stale manifest was read only once across claim + open + GC.
        expect(listCounts.get('workspaces')).toBe(1);
        expect(listCounts.get('documents')).toBe(1);
        expect(manifestReadCounts.get(`documents/${staleId}/manifest.json`)).toBe(1);
        expect(existsSync(dirname(stale.ref))).toBe(true);

        const removedCount = await store.collectStaleDocuments();
        expect(removedCount).toBe(1);
        expect(manifestReadCounts.get(`documents/${staleId}/manifest.json`)).toBe(1);
        expect(existsSync(dirname(stale.ref))).toBe(false);
        expect(existsSync(dirname(interrupted.ref))).toBe(true);
        expect(existsSync(dirname(unshownDirty.ref))).toBe(true);
        expect(interruptedId).not.toBe(unshownDirtyId);
    });

    it('retries startup discovery on a later claim after a transient documents/ listing error', async () => {
        const unshownDirty = await store.createDocumentFromSource(new TextEncoder().encode('TRANSIENT-EIO'), {
            ext: 'pdf',
            ownerWebContentsId: 7,
        });
        await unshownDirty.doc.setDrafts(1, { note: 'must survive transient EIO' });
        await restart();

        const docStore = store.getDocumentStore();
        const realPort = docStore.port;
        let failFirstDocumentsList = true;
        docStore.port = {
            ...realPort,
            list: async (dir) => {
                if (dir === 'documents' && failFirstDocumentsList) {
                    failFirstDocumentsList = false;
                    throw Object.assign(new Error('EIO: transient documents list failure'), { code: 'EIO' });
                }
                return realPort.list(dir);
            },
        };

        // First claim sees transient EIO and degrades safely without permanently caching an empty result.
        expect(await checkpoints.claimWorkspaceCheckpoint(9)).toBeNull();

        // Subsequent claim retries discovery and recovers the dirty orphan once documents/ is readable again.
        const recovered = await checkpoints.claimWorkspaceCheckpoint(9);
        expect(recovered?.tabs).toMatchObject([{ workingCopyRef: unshownDirty.ref, isDirty: true }]);
    });

    it('serves exact-ref range reads without path realpath/lstat churn while preserving owner isolation and replacement checks', async () => {
        const pdf = await writeTemp('fast-range.pdf', ORIGINAL);
        const entry = await store.openDocumentFromFile(pdf, { ownerWebContentsId: 41 });

        const bytes = await handleFileReadRange({ senderId: 41 }, entry.ref, 0, ORIGINAL.byteLength);
        expect(bytes).toEqual(ORIGINAL);

        // Owner isolation still rejects a different sender for the exact store ref.
        await expect(handleFileReadRange({ senderId: 99 }, entry.ref, 0, ORIGINAL.byteLength)).rejects.toThrow('reads only allowed');

        // Replacing the file on disk invalidates the single-open handle admission check.
        const replacement = await writeTemp('fast-range-replacement.pdf', EDITED);
        await rename(replacement, pdf);
        await expect(handleFileReadRange({ senderId: 41 }, entry.ref, 0, ORIGINAL.byteLength)).rejects.toThrow('original document changed');
    });

    it('caches kept-original notices across opens and invalidates on remember/forget', async () => {
        const notices = await import('@electron/file-access/keptOriginalNotices');
        const original = await writeTemp('cached-notice-source.pdf', ORIGINAL);
        const kept = await writeTemp('cached-notice-source (original).pdf', ORIGINAL);

        expect(await notices.findKeptOriginal(original)).toBeUndefined();
        expect(await notices.findKeptOriginal(original)).toBeUndefined();

        await notices.rememberKeptOriginal(original, kept);
        expect(await notices.findKeptOriginal(original)).toBe(kept);

        await notices.forgetKeptOriginal(original);
        expect(await notices.findKeptOriginal(original)).toBeUndefined();
    });
});
