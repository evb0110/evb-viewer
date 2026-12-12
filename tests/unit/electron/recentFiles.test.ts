import {
    mkdirSync,
    mkdtempSync,
    readFileSync,
    readdirSync,
    renameSync,
    rmSync,
    statSync,
    unlinkSync,
    utimesSync,
    writeFileSync,
} from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type * as FsPromises from 'node:fs/promises';

// The first import transforms each module graph, which takes seconds on a loaded
// machine. Collection pays that once, outside every test and hook budget; tests
// re-import these after resetModules from the transform cache.
await import('@electron/recentFiles');
await import('@electron/recentReadingViews');
await import('@electron/file-access/documentStore');
await import('@electron/features/djvu/main/viewing');
await import('@electron/features/djvu/main/djvuPageSourceInfoCache');

const mocks = vi.hoisted(() => {
    const app = { getPath: vi.fn() };
    const settings = { rememberDocumentView: true };
    const logger = {
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    };
    let actualStat: ((...args: unknown[]) => Promise<unknown>) | null = null;
    const stat = vi.fn((...args: unknown[]) => {
        if (!actualStat) {
            throw new Error('fs/promises stat mock was not initialized');
        }
        return actualStat(...args);
    });
    return {
        app,
        settings,
        logger,
        resetStat: () => {
            stat.mockImplementation((...args: unknown[]) => {
                if (!actualStat) {
                    throw new Error('fs/promises stat mock was not initialized');
                }
                return actualStat(...args);
            });
        },
        setActualStat: (implementation: (...args: unknown[]) => Promise<unknown>) => {
            actualStat = implementation;
        },
        stat,
    };
});

vi.mock('@electron/settings', () => ({ loadSettings: async () => mocks.settings }));
vi.mock('electron', () => ({ app: mocks.app }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));
vi.mock('fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof FsPromises>();
    mocks.setActualStat((...args: unknown[]) => actual.stat(...(args as Parameters<typeof actual.stat>)));
    mocks.resetStat();
    return {
        ...actual,
        stat: mocks.stat,
    };
});

async function loadRecentFilesModule() {
    vi.resetModules();
    return import('@electron/recentFiles');
}

describe('recentFiles persistence', () => {
    let appDataDir = '';
    let userDataDir = '';

    beforeEach(() => {
        vi.clearAllMocks();
        mocks.settings.rememberDocumentView = true;
        delete process.env.EVB_AUTOMATION_BOOTSTRAP_DEV_PROFILE;
        mocks.resetStat();
        appDataDir = mkdtempSync(join(tmpdir(), 'evb-recentFiles-app-data-'));
        userDataDir = mkdtempSync(join(tmpdir(), 'evb-recentFiles-'));

        vi.stubEnv('EVB_APP_STATE_DIR', userDataDir);
        vi.stubEnv('TMPDIR', userDataDir);
        vi.stubEnv('TEMP', userDataDir);
        vi.stubEnv('TMP', userDataDir);
        mocks.app.getPath.mockImplementation((name: string) => {
            if (name === 'appData') {
                return appDataDir;
            }

            if (name === 'userData') {
                return userDataDir;
            }

            return userDataDir;
        });
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllEnvs();
        rmSync(appDataDir, {
            recursive: true,
            force: true,
        });
        rmSync(userDataDir, {
            recursive: true,
            force: true,
        });
    });

    async function openDocument(originalPath: string) {
        const store = await import('@electron/file-access/documentStore');
        await store.setDocumentStoreRootForTests(join(userDataDir, 'store'));
        return (await store.openDocumentFromFile(originalPath, { ownerWebContentsId: 42 })).ref;
    }

    /** The ref of a document opened and closed again: it maps to no file any more. */
    async function closedDocumentRef() {
        const store = await import('@electron/file-access/documentStore');
        await store.setDocumentStoreRootForTests(join(userDataDir, 'store'));
        const entry = await store.openDocumentFromFile(writeFixture('closed.pdf', 'closed'), { ownerWebContentsId: 42 });
        await store.discardOpenDocument(entry);
        return entry.ref;
    }

    function writeFixture(name: string, contents = name) {
        const filePath = join(userDataDir, name);
        writeFileSync(filePath, contents);
        return filePath;
    }

    it('persists recent files across cache reinitialization and keeps the newest duplicate first', async () => {
        const fileA = writeFixture('alpha.pdf');
        const fileB = writeFixture('beta.pdf');

        let recentFiles = await loadRecentFilesModule();
        await recentFiles.addRecentFile(fileA);
        await recentFiles.addRecentFile(fileB);
        await recentFiles.addRecentFile(fileA);

        expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileA, fileB]);
        expect(recentFiles.getRecentFilesSync()).toEqual([fileA, fileB]);

        recentFiles = await loadRecentFilesModule();
        expect(recentFiles.getRecentFilesSync()).toEqual([]);

        await recentFiles.initRecentFilesCache();

        expect(recentFiles.getRecentFilesSync()).toEqual([fileA, fileB]);
        expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileA, fileB]);
    });

    it('serializes concurrent additions without losing either persisted entry', async () => {
        const fileA = writeFixture('concurrent-alpha.pdf');
        const fileB = writeFixture('concurrent-beta.pdf');
        let recentFiles = await loadRecentFilesModule();

        await Promise.all([recentFiles.addRecentFile(fileA), recentFiles.addRecentFile(fileB)]);

        expect(new Set(recentFiles.getRecentFilesSync())).toEqual(new Set([fileA, fileB]));
        recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();
        expect(new Set(recentFiles.getRecentFilesSync())).toEqual(new Set([fileA, fileB]));
    });

    it('persists the original document identity instead of a managed working-copy path', async () => {
        const originalPath = writeFixture('original.pdf', 'original');

        const recentFiles = await loadRecentFilesModule();
        const workingCopyStore = await import('@electron/file-access/documentStore');
        const workingPath = await openDocument(originalPath);

        await recentFiles.addRecentFile(workingPath, 42);

        expect(recentFiles.getRecentFilesSync()).toEqual([originalPath]);
        expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([originalPath]);
        await workingCopyStore.setDocumentStoreRootForTests(join(userDataDir, 'store'));
    });

    describe('reading views', () => {
        const readingView = {
            currentPage: 27,
            pageCount: 40,
            zoom: 1.85,
            zoomMode: 'custom' as const,
            viewMode: 'single' as const,
            continuousScroll: true,
            viewRotation: 0 as const,
        };

        function openWorkingCopy(originalPath: string, _name: string) {
            return openDocument(originalPath);
        }

        async function load() {
            const recentFiles = await loadRecentFilesModule();
            const readingViews = await import('@electron/recentReadingViews');
            const workingCopyStore = await import('@electron/file-access/documentStore');
            return {
                recentFiles,
                readingViews,
                workingCopyStore,
            };
        }

        it('does not bring back a removed or cleared entry', async () => {
            const originalPath = writeFixture('forgotten.pdf');
            const { recentFiles, readingViews, workingCopyStore } = await load();
            const workingPath = await openWorkingCopy(originalPath, 'forgotten');
            await recentFiles.addRecentFile(workingPath, 42);
            await recentFiles.removeRecentFile(originalPath);
            await readingViews.rememberRecentReadingView(workingPath, readingView, 42);
            expect(await recentFiles.getRecentFiles()).toEqual([]);

            await recentFiles.addRecentFile(workingPath, 42);
            await recentFiles.clearRecentFiles();
            await readingViews.rememberRecentReadingView(workingPath, readingView, 42);
            expect(await recentFiles.getRecentFiles()).toEqual([]);

            await recentFiles.addRecentFile(workingPath, 42);
            expect(await readingViews.getRecentReadingView(workingPath, 42)).toBeNull();
            await workingCopyStore.setDocumentStoreRootForTests(join(userDataDir, 'store'));
        });

        it('binds a view left after a Save to the saved file, so it reopens where the reader left it', async () => {
            const originalPath = writeFixture('saved.pdf', 'saved bytes');
            const { recentFiles, readingViews, workingCopyStore } = await load();
            const workingPath = await openWorkingCopy(originalPath, 'saved');
            await recentFiles.addRecentFile(workingPath, 42);
            const entry = workingCopyStore.requireOpenDocument(workingPath);
            const edited = writeFixture('edited.pdf', 'edited and longer bytes');
            expect(
                await workingCopyStore.saveOpenDocument(entry, '1' as never, { commit: { kind: 'rewrite', source: edited } }),
            ).toMatchObject({ status: 'saved' });
            await readingViews.rememberRecentReadingView(workingPath, readingView, 42);
            await workingCopyStore.discardOpenDocument(entry);

            expect(readFileSync(originalPath, 'utf8')).toBe('edited and longer bytes');
            expect(
                await readingViews.readRecentReadingViewOf({
                    originalPath,
                    ...readingViews.readingViewSourceOf(statSync(originalPath, { bigint: true })),
                }),
            ).toEqual(readingView);
            await workingCopyStore.setDocumentStoreRootForTests(join(userDataDir, 'store'));
        });
    });

    it('persists the exact original identity when its filename ends in whitespace', async () => {
        const originalPath = writeFixture('original.pdf ', 'original');

        const recentFiles = await loadRecentFilesModule();
        const workingCopyStore = await import('@electron/file-access/documentStore');
        const workingPath = await openDocument(originalPath);

        await recentFiles.addRecentFile(workingPath, 42);

        expect(recentFiles.getRecentFilesSync()).toEqual([originalPath]);
        await workingCopyStore.setDocumentStoreRootForTests(join(userDataDir, 'store'));
    });

    it('refuses to persist an unmapped managed working-copy temp path', async () => {
        const recentFiles = await loadRecentFilesModule();
        const workingPath = await closedDocumentRef();

        await recentFiles.addRecentFile(workingPath, 42);

        expect(recentFiles.getRecentFilesSync()).toEqual([]);
        expect(mocks.logger.warn).toHaveBeenCalledWith('Refusing to persist unmapped managed working-copy path as recent', {
            filePath: workingPath,
        });
    });

    it('logs filtered entries and leaves them on disk for a later compatible reader', async () => {
        const validPath = join(userDataDir, 'missing-compatible.pdf');
        const storagePath = join(userDataDir, 'recentFiles.json');
        const persisted = {
            version: 1,
            futureStoreField: 'kept on disk until a write',
            files: [
                {
                    originalPath: validPath,
                    fileName: 'missing-compatible.pdf',
                    timestamp: 123,
                    fileSize: 7,
                    modifiedAt: 122,
                    futureEntryField: true,
                },
                {
                    originalPath: 'relative.pdf',
                    fileName: 'relative.pdf',
                    timestamp: 124,
                    fileSize: 8,
                },
            ],
        };
        writeFileSync(storagePath, JSON.stringify(persisted));

        const recentFiles = await loadRecentFilesModule();

        await expect(recentFiles.getRecentFiles()).resolves.toEqual([
            {
                originalPath: validPath,
                backend: 'electron',
                fileName: 'missing-compatible.pdf',
                timestamp: 123,
                fileSize: 7,
                modifiedAt: 122,
            },
        ]);
        expect(JSON.parse(readFileSync(storagePath, 'utf-8'))).toEqual(persisted);
        expect(mocks.logger.warn).toHaveBeenCalledWith('Dropped invalid recent file entry', { index: 1 });
    });

    it('does not reject a user document merely because its folder starts with pdf-work-', async () => {
        const userFolder = join(appDataDir, 'pdf-work-publications');
        mkdirSync(userFolder);
        const filePath = join(userFolder, 'paper.pdf');
        writeFileSync(filePath, 'paper');
        const recentFiles = await loadRecentFilesModule();

        await recentFiles.addRecentFile(filePath);

        expect(recentFiles.getRecentFilesSync()).toEqual([filePath]);
    });

    it('preserves an existing target and removes staged data when atomic promotion fails', async () => {
        const filePath = writeFixture('atomic-failure.pdf');
        const storagePath = join(userDataDir, 'recentFiles.json');
        mkdirSync(storagePath);
        const recentFiles = await loadRecentFilesModule();

        await expect(recentFiles.addRecentFile(filePath)).rejects.toThrow();

        expect(readdirSync(storagePath)).toEqual([]);
        expect(readdirSync(userDataDir).sort()).toEqual(['atomic-failure.pdf', 'recentFiles.json']);
    });

    it('quarantines malformed persisted JSON and writes a clean empty store', async () => {
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(storagePath, '{malformed');

        const recentFiles = await loadRecentFilesModule();

        await expect(recentFiles.getRecentFiles()).resolves.toEqual([]);
        expect(JSON.parse(readFileSync(storagePath, 'utf-8'))).toEqual({
            version: 1,
            files: [],
        });
        const quarantinedName = readdirSync(userDataDir).find((name) => /^recentFiles\.json\.\d+\.corrupt$/u.test(name));
        expect(quarantinedName).toBeDefined();
        expect(mocks.logger.warn).toHaveBeenCalledWith('Quarantined corrupt recent-files state', {
            path: join(userDataDir, quarantinedName!),
        });
    });

    it('propagates an existing-store read failure instead of returning an empty recent list', async () => {
        const storagePath = join(userDataDir, 'recentFiles.json');
        mkdirSync(storagePath);
        const recentFiles = await loadRecentFilesModule();

        await expect(recentFiles.getRecentFiles()).rejects.toThrow();
        expect(readdirSync(storagePath)).toEqual([]);
    });

    it('preserves missing files when rebuilding the cache from disk', async () => {
        const filePath = writeFixture('stale.pdf');

        let recentFiles = await loadRecentFilesModule();
        await recentFiles.addRecentFile(filePath);
        expect(recentFiles.getRecentFilesSync()).toEqual([filePath]);

        unlinkSync(filePath);

        recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();

        expect(recentFiles.getRecentFilesSync()).toEqual([filePath]);
        expect(await recentFiles.getRecentFiles()).toEqual([expect.objectContaining({ originalPath: filePath })]);
        expect(JSON.parse(readFileSync(join(userDataDir, 'recentFiles.json'), 'utf-8'))).toEqual({
            version: 1,
            files: [expect.objectContaining({ originalPath: filePath })],
        });
        await recentFiles.removeRecentFile(filePath);
        expect(recentFiles.getRecentFilesSync()).toEqual([]);
    });

    it('does not restore filtered missing files after removing a visible entry', async () => {
        const visibleA = writeFixture('visible-a.pdf');
        const visibleB = writeFixture('visible-b.pdf');
        const missingPath = join(userDataDir, 'missing-output.pdf');
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: [
                    {
                        originalPath: visibleA,
                        fileName: 'visible-a.pdf',
                        timestamp: 3,
                        fileSize: 1,
                    },
                    {
                        originalPath: missingPath,
                        fileName: 'missing-output.pdf',
                        timestamp: 2,
                        fileSize: 1,
                    },
                    {
                        originalPath: visibleB,
                        fileName: 'visible-b.pdf',
                        timestamp: 1,
                        fileSize: 1,
                    },
                ],
            }),
        );
        const recentFiles = await loadRecentFilesModule();

        await recentFiles.initRecentFilesCache();
        expect(recentFiles.getRecentFilesSync()).toEqual([visibleA, missingPath, visibleB]);

        await recentFiles.removeRecentFile(visibleA);

        expect(recentFiles.getRecentFilesSync()).toEqual([missingPath, visibleB]);
        expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([missingPath, visibleB]);
        const persisted = JSON.parse(readFileSync(storagePath, 'utf-8')) as { files: Array<{ originalPath: string }> };
        expect(persisted.files.map((file) => file.originalPath)).toEqual([missingPath, visibleB]);

        // Removing an entry that is not there leaves the saved file untouched.
        const savedBytes = readFileSync(storagePath, 'utf-8');
        utimesSync(storagePath, 1_000, 1_000);
        await recentFiles.removeRecentFile(visibleA);
        expect(readFileSync(storagePath, 'utf-8')).toBe(savedBytes);
        expect(statSync(storagePath).mtimeMs).toBe(1_000_000);
    });

    it('clears persisted storage and the synchronous cache together', async () => {
        const filePath = writeFixture('clear-me.pdf');

        let recentFiles = await loadRecentFilesModule();
        await recentFiles.addRecentFile(filePath);
        expect(recentFiles.getRecentFilesSync()).toEqual([filePath]);

        await recentFiles.clearRecentFiles();

        expect(recentFiles.getRecentFilesSync()).toEqual([]);

        recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();

        expect(recentFiles.getRecentFilesSync()).toEqual([]);
        expect(await recentFiles.getRecentFiles()).toEqual([]);
    });

    it('removes an entry whose file is gone when asked, and only then', async () => {
        const filePath = writeFixture('gone-on-open.pdf');
        const recentFiles = await loadRecentFilesModule();
        await recentFiles.addRecentFile(filePath);

        await expect(recentFiles.removeRecentFileIfMissing(filePath)).resolves.toBe(false);
        expect(recentFiles.getRecentFilesSync()).toEqual([filePath]);

        unlinkSync(filePath);

        await expect(recentFiles.removeRecentFileIfMissing(filePath)).resolves.toBe(true);
        expect(recentFiles.getRecentFilesSync()).toEqual([]);
        expect(JSON.parse(readFileSync(join(userDataDir, 'recentFiles.json'), 'utf-8')).files).toEqual([]);
        await expect(recentFiles.removeRecentFileIfMissing(filePath)).resolves.toBe(false);
    });

    it('keeps an entry whose file cannot be checked or whose volume is not mounted', async () => {
        const offlineVolumePath = '/Volumes/Offline Drive/Books/document.pdf';
        const paths = [
            join(userDataDir, 'not-a-directory', 'document.pdf'),
            join(userDataDir, 'io-error.pdf'),
            join(userDataDir, 'permission-denied.pdf'),
            offlineVolumePath,
        ];
        writeFileSync(
            join(userDataDir, 'recentFiles.json'),
            JSON.stringify({
                version: 1,
                files: paths.map((originalPath, index) => ({
                    originalPath,
                    fileName: originalPath.split('/').at(-1),
                    timestamp: index + 1,
                    fileSize: 9,
                })),
            }),
        );
        mocks.stat.mockImplementation((path: unknown) => {
            const code = path === paths[0] ? 'ENOTDIR' : path === paths[1] ? 'EIO' : path === paths[2] ? 'EACCES' : 'ENOENT';
            return Promise.reject(Object.assign(new Error(code), { code }));
        });

        const recentFiles = await loadRecentFilesModule();
        for (const path of paths) {
            await expect(recentFiles.removeRecentFileIfMissing(path)).resolves.toBe(false);
        }
        expect(recentFiles.getRecentFilesSync()).toEqual(paths);
        expect(mocks.stat).toHaveBeenCalledWith('/Volumes/Offline Drive');
    });

    it('settles a pending Windows atomicReplace journal on ENOENT instead of returning an empty recent list', async () => {
        const originalPlatform = process.platform;
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        try {
            const pdfPath = writeFixture('recovered.pdf', 'pdf bytes');
            const storagePath = join(userDataDir, 'recentFiles.json');
            const stagedPath = join(userDataDir, '.staged.tmp');
            const backupPath = `${storagePath}.bak-0123456789abcdef`;
            const journalPath = `${storagePath}.evb-atomic-replace.json`;
            writeFileSync(
                storagePath,
                JSON.stringify({
                    version: 1,
                    files: [
                        {
                            originalPath: pdfPath,
                            fileName: 'recovered.pdf',
                            timestamp: 123,
                            fileSize: 9,
                        },
                    ],
                }),
            );
            writeFileSync(stagedPath, JSON.stringify({ version: 1, files: [] }));
            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(storagePath))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(stagedPath))!.getSnapshotForJournal();
            writeFileSync(
                journalPath,
                JSON.stringify({
                    version: 1,
                    sourcePath: stagedPath,
                    destinationPath: storagePath,
                    backupPath,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );
            renameSync(storagePath, backupPath);

            const recentFiles = await loadRecentFilesModule();
            const files = await recentFiles.getRecentFiles();
            expect(files.map((file) => file.originalPath)).toEqual([pdfPath]);
            expect(readdirSync(userDataDir)).not.toContain('recentFiles.json.evb-atomic-replace.json');
        } finally {
            Object.defineProperty(process, 'platform', { configurable: true, value: originalPlatform });
        }
    });

    it('renders persisted recent files on cold startup without blocking behind per-entry stat fan-out', async () => {
        const fileA = writeFixture('cold-a.pdf', 'alpha-bytes');
        const fileB = writeFixture('cold-b.pdf', 'beta-bytes');
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: [
                    { originalPath: fileA, fileName: 'cold-a.pdf', timestamp: 20, fileSize: 1 },
                    { originalPath: fileB, fileName: 'cold-b.pdf', timestamp: 10, fileSize: 1 },
                ],
            }),
        );

        // Simulate a slow HDD / offline share where stat would block indefinitely if called eagerly.
        mocks.stat.mockImplementation(() => new Promise(() => undefined));

        const recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();
        expect(recentFiles.getRecentFilesSync()).toEqual([fileA, fileB]);
        expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileA, fileB]);
        expect(mocks.stat).not.toHaveBeenCalled();
    });

    it('refreshes stale metadata asynchronously through the serialized owner without resurrecting removed entries', async () => {
        const fileA = writeFixture('meta-a.pdf', 'updated-alpha-bytes');
        const fileB = writeFixture('meta-b.pdf', 'updated-beta-bytes');
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: [
                    { originalPath: fileA, fileName: 'meta-a.pdf', timestamp: 20, fileSize: 1 },
                    { originalPath: fileB, fileName: 'meta-b.pdf', timestamp: 10, fileSize: 1 },
                ],
            }),
        );

        const recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();

        const statStarted = Promise.withResolvers<void>();
        const releaseStat = Promise.withResolvers<void>();
        const defaultStat = mocks.stat.getMockImplementation()!;
        mocks.stat.mockImplementation(async (targetPath: unknown, ...rest: unknown[]) => {
            if (targetPath === fileA) {
                statStarted.resolve();
                await releaseStat.promise;
            }
            return defaultStat(targetPath, ...rest);
        });

        const refreshing = recentFiles.refreshRecentFilesMetadata();
        await statStarted.promise;

        // Removing fileA while background metadata refresh is in flight must never be overwritten.
        await recentFiles.removeRecentFile(fileA);
        releaseStat.resolve();
        await expect(refreshing).resolves.toBe(true);

        const current = await recentFiles.getRecentFiles();
        expect(current.map((file) => file.originalPath)).toEqual([fileB]);
        expect(current[0]?.fileSize).toBe(Buffer.byteLength('updated-beta-bytes'));
        expect(typeof current[0]?.modifiedAt).toBe('number');
        const persisted = JSON.parse(readFileSync(storagePath, 'utf-8')) as { files: Array<{ originalPath: string; fileSize: number }> };
        expect(persisted.files.map((file) => file.originalPath)).toEqual([fileB]);
        expect(persisted.files[0]?.fileSize).toBe(Buffer.byteLength('updated-beta-bytes'));
    });

    it('stops submitting additional background stat calls after a stat timeout so offline shares stay within concurrency limits', async () => {
        const paths = Array.from({ length: 12 }, (_, index) => writeFixture(`offline-${index}.pdf`, `bytes-${index}`));
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: paths.map((filePath, index) => ({
                    originalPath: filePath,
                    fileName: `offline-${index}.pdf`,
                    timestamp: 100 - index,
                    fileSize: 1,
                })),
            }),
        );

        const firstStatStarted = Promise.withResolvers<void>();
        // Hang every stat call indefinitely so the first concurrency wave hits RECENT_FILE_STAT_TIMEOUT_MS.
        mocks.stat.mockImplementation(() => {
            firstStatStarted.resolve();
            return new Promise(() => undefined);
        });

        const recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        try {
            const refreshing = recentFiles.refreshRecentFilesMetadata();
            await firstStatStarted.promise;
            await vi.advanceTimersByTimeAsync(1_600);
            await expect(refreshing).resolves.toBe(false);
            expect(mocks.stat.mock.calls.length).toBeLessThanOrEqual(6);
            expect(recentFiles.getRecentFilesSync()).toEqual(paths);
        } finally {
            vi.useRealTimers();
        }
    });

    it('skips stale background metadata patches when an entry is updated by addRecentFile while another entry is still being inspected', async () => {
        const fileA = writeFixture('race-a.pdf', 'initial-a');
        const fileB = writeFixture('race-b.pdf', 'initial-b');
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: [
                    { originalPath: fileA, fileName: 'race-a.pdf', timestamp: 20, fileSize: 1 },
                    { originalPath: fileB, fileName: 'race-b.pdf', timestamp: 10, fileSize: 1 },
                ],
            }),
        );

        const realStat = mocks.stat.getMockImplementation()!;
        const statAFinished = Promise.withResolvers<void>();
        const statBStarted = Promise.withResolvers<void>();
        const releaseStatB = Promise.withResolvers<void>();
        let sawInitialStatA = false;
        mocks.stat.mockImplementation(async (path: unknown) => {
            if (path === fileA && !sawInitialStatA) {
                sawInitialStatA = true;
                const info = await realStat(path);
                statAFinished.resolve();
                return info;
            }
            if (path === fileB) {
                statBStarted.resolve();
                await releaseStatB.promise;
            }
            return realStat(path);
        });

        const recentFiles = await loadRecentFilesModule();
        await recentFiles.initRecentFilesCache();
        const refreshing = recentFiles.refreshRecentFilesMetadata();
        await Promise.all([statAFinished.promise, statBStarted.promise]);

        // Update fileA on disk and re-add it while fileB's stat is still paused.
        const newerContents = 'newer-file-a-contents-from-concurrent-open';
        writeFileSync(fileA, newerContents);
        await recentFiles.addRecentFile(fileA);

        releaseStatB.resolve();
        await expect(refreshing).resolves.toBe(true);

        const current = await recentFiles.getRecentFiles();
        const entryA = current.find((entry) => entry.originalPath === fileA);
        const entryB = current.find((entry) => entry.originalPath === fileB);
        expect(entryA?.fileSize).toBe(Buffer.byteLength(newerContents));
        expect(entryB?.fileSize).toBe(Buffer.byteLength('initial-b'));
    });

    it('expires the in-memory recent-files cache using monotonic time even after a backward wall-clock jump', async () => {
        const fileA = writeFixture('ttl-a.pdf', 'alpha');
        const fileB = writeFixture('ttl-b.pdf', 'beta');
        const storagePath = join(userDataDir, 'recentFiles.json');
        writeFileSync(
            storagePath,
            JSON.stringify({
                version: 1,
                files: [{ originalPath: fileA, fileName: 'ttl-a.pdf', timestamp: 10, fileSize: 5 }],
            }),
        );

        let monotonicNowMs = 100;
        const performanceNowSpy = vi.spyOn(performance, 'now').mockImplementation(() => monotonicNowMs);
        vi.useFakeTimers({ toFake: ['Date'] });
        try {
            const recentFiles = await loadRecentFilesModule();
            expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileA]);

            // External disk change should remain hidden while within CACHE_TTL_MS (5_000ms).
            writeFileSync(
                storagePath,
                JSON.stringify({
                    version: 1,
                    files: [{ originalPath: fileB, fileName: 'ttl-b.pdf', timestamp: 20, fileSize: 4 }],
                }),
            );
            monotonicNowMs += 2_000;
            expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileA]);

            // Jump wall-clock Date.now() backward by an hour while monotonic time passes CACHE_TTL_MS.
            vi.setSystemTime(Date.now() - 60 * 60_000);
            monotonicNowMs += 3_000;
            expect((await recentFiles.getRecentFiles()).map((file) => file.originalPath)).toEqual([fileB]);
        } finally {
            performanceNowSpy.mockRestore();
        }
    });
});
