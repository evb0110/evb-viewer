import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    parseLegacyRecentFilesCookieSnapshot,
    parseRecentFilesPayload,
    readBrowserRecentFilesSnapshot,
    RECENT_FILES_COOKIE_KEY,
} from '@app/utils/recentFilesPersistence';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import type { IRecentFile } from '@contracts/shared';
import { parseDocumentRef } from '@contracts/documentRef';
import { requireEpochMs } from '@contracts/timestamps';

function stubBrowserStorage(options: { cookie?: string; storage?: Record<string, string> }) {
    const storage = options.storage ?? {};
    const cookieWrites: string[] = [];
    let currentCookie = options.cookie ?? '';
    vi.stubGlobal('document', {
        get cookie() {
            return currentCookie;
        },
        set cookie(value: string) {
            cookieWrites.push(value);
            if (value.includes('Max-Age=0')) {
                currentCookie = '';
                return;
            }
            const [pair] = value.split(';');
            if (pair) {
                currentCookie = pair;
            }
        },
    });
    vi.stubGlobal('location', { protocol: 'http:' });
    vi.stubGlobal('window', {
        localStorage: {
            getItem: (key: string) => storage[key] ?? null,
            setItem: (key: string, value: string) => {
                storage[key] = value;
            },
        },
    });
    return {
        cookieWrites,
        storage,
    };
}

function compactPayload(
    options: {
        truncated?: boolean;
        path?: string;
    } = {},
) {
    return JSON.stringify({
        v: 1,
        t: options.truncated ?? false,
        f: [[options.path ?? 'browser://documents/example', 'example.pdf', 123, 456, 'browser', 789]],
    });
}

function makeRecentFile(index: number, fileName = `document-${index}.pdf`): IRecentFile {
    const originalPath = parseDocumentRef(`browser://documents/doc-${index}`);
    if (!originalPath) {
        throw new Error('Invalid test document ref');
    }
    return {
        originalPath,
        backend: 'browser',
        fileName,
        timestamp: requireEpochMs(1_700_000_000_000 + index),
        fileSize: 1024 + index,
        modifiedAt: requireEpochMs(1_700_000_000_000 + index),
    };
}

describe('recentFilesPersistence', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('keeps compact tuples without a modified-time token compatible', () => {
        const snapshot = parseLegacyRecentFilesCookieSnapshot(
            JSON.stringify({
                v: 1,
                t: false,
                f: [['/tmp/legacy.pdf', 'legacy.pdf', 123, 456]],
            }),
        );

        expect(snapshot.recentFiles).toEqual([
            {
                originalPath: '/tmp/legacy.pdf',
                backend: 'electron',
                fileName: 'legacy.pdf',
                timestamp: 123,
                fileSize: 456,
            },
        ]);
    });

    it('prefers canonical local storage over a stale legacy cookie and expires the cookie', () => {
        const localFiles = [makeRecentFile(2, 'newer.pdf'), makeRecentFile(1, 'older.pdf')];
        const browser = stubBrowserStorage({
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload({ truncated: true }))}`,
            storage: { [BROWSER_RECENT_FILES_STORAGE_KEY]: JSON.stringify(localFiles) },
        });

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot.truncated).toBe(false);
        expect(snapshot.recentFiles.map((file) => file.fileName)).toEqual(['newer.pdf', 'older.pdf']);
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toEqual(localFiles);
        expect(browser.cookieWrites).toEqual([`${RECENT_FILES_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax`]);
    });

    it('migrates missing local storage from a legacy cookie snapshot and expires the cookie', () => {
        const browser = stubBrowserStorage({ cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload())}` });

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.recentFiles[0]?.originalPath).toBe('browser://documents/example');
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toEqual(snapshot.recentFiles);
        expect(browser.cookieWrites).toEqual([`${RECENT_FILES_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax`]);
    });

    it('preserves truncated legacy cookie snapshots without marking them complete', () => {
        const browser = stubBrowserStorage({
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload({ truncated: true }))}`,
        });

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.truncated).toBe(true);
        expect(snapshot.recentFiles).toHaveLength(1);
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toMatchObject({
            truncated: true,
            files: snapshot.recentFiles,
        });
        expect(browser.cookieWrites).toEqual([`${RECENT_FILES_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax`]);
    });

    it('resolves absent browser storage as an empty snapshot without touching cookies', () => {
        const browser = stubBrowserStorage({});

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot).toEqual({
            recentFiles: [],
            hasSnapshot: true,
            truncated: false,
        });
        expect(browser.cookieWrites).toEqual([]);
    });

    it('keeps only the newest entry for each recent file path', () => {
        const snapshot = parseLegacyRecentFilesCookieSnapshot(
            JSON.stringify({
                v: 1,
                t: false,
                f: [
                    ['/tmp/example.pdf', 'example-new.pdf', 3, 456],
                    ['/tmp/other.pdf', 'other.pdf', 2, 123],
                    ['/tmp/example.pdf', 'example-old.pdf', 1, 456],
                ],
            }),
        );

        expect(snapshot.recentFiles.map((file) => file.fileName)).toEqual(['example-new.pdf', 'other.pdf']);
    });

    it('drops legacy recent files whose backend cannot be inferred', () => {
        const recentFiles = parseRecentFilesPayload(
            JSON.stringify({
                files: [
                    {
                        originalPath: 'relative.pdf',
                        fileName: 'relative.pdf',
                        timestamp: 1,
                    },
                    {
                        originalPath: 'browser://documents/known',
                        fileName: 'known.pdf',
                        timestamp: 2,
                    },
                ],
            }),
        );

        expect(recentFiles).toEqual([
            {
                originalPath: 'browser://documents/known',
                backend: 'browser',
                fileName: 'known.pdf',
                timestamp: 2,
            },
        ]);
    });

    it('keeps local storage intact when strict parsing rejects one invalid entry among valid entries', () => {
        const storedEntries: unknown[] = [
            ...Array.from({ length: 12 }, (_, index) => makeRecentFile(index + 1)),
            {
                originalPath: 'not-a-valid-ref',
                backend: 'unknown-backend',
                fileName: 'bad.pdf',
                timestamp: 1,
            },
        ];
        const rawStored = JSON.stringify(storedEntries);
        const cookieFiles = Array.from({ length: 10 }, (_, index) => makeRecentFile(index + 1));
        const cookiePayload = JSON.stringify({
            v: 1,
            t: false,
            f: cookieFiles.map((file) => [file.originalPath, file.fileName, file.timestamp, file.fileSize, file.backend, file.modifiedAt]),
        });
        const browser = stubBrowserStorage({
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(cookiePayload)}`,
            storage: { [BROWSER_RECENT_FILES_STORAGE_KEY]: rawStored },
        });

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.recentFiles).toHaveLength(10);
        expect(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY]).toBe(rawStored);
    });

    it('does not write local storage when reading localStorage throws', () => {
        const setItem = vi.fn();
        vi.stubGlobal('document', {
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload())}`,
        });
        vi.stubGlobal('location', { protocol: 'http:' });
        vi.stubGlobal('window', {
            localStorage: {
                getItem: () => {
                    throw new Error('SecurityError: storage denied');
                },
                setItem,
            },
        });

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.recentFiles[0]?.originalPath).toBe('browser://documents/example');
        expect(setItem).not.toHaveBeenCalled();
    });

    it('backfills local storage from cookie when stored JSON is unparseable', () => {
        const browser = stubBrowserStorage({
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload())}`,
            storage: { [BROWSER_RECENT_FILES_STORAGE_KEY]: 'not json' },
        });

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toEqual(snapshot.recentFiles);
    });
});
