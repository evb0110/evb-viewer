import {afterEach, describe, expect, it, vi} from 'vitest';
import {
    parseRecentFilesCookieSnapshot,
    readBrowserRecentFilesSnapshot,
    RECENT_FILES_COOKIE_KEY,
    serializeRecentFilesCookieSnapshot,
    writeRecentFilesCookieSnapshot,
} from '@app/utils/recentFilesPersistence';
import {BROWSER_RECENT_FILES_STORAGE_KEY, BROWSER_SSR_COOKIE_MAX_AGE_SECONDS} from '@app/utils/browserRuntimePersistence';
import type {IRecentFile} from '@contracts/shared';
import {parseDocumentRef} from '@contracts/documentRef';
import {requireEpochMs} from '@contracts/timestamps';

function stubBrowserStorage(options: {
    cookie?: string;
    protocol?: 'http:' | 'https:';
    storage?: Record<string, string>;
    throwOnSet?: boolean;
}) {
    const storage = options.storage ?? {};
    const cookieWrites: string[] = [];
    let currentCookie = options.cookie ?? '';
    vi.stubGlobal('document', {
        get cookie() {
            return currentCookie;
        },
        set cookie(value: string) {
            cookieWrites.push(value);
            const [pair] = value.split(';');
            if (pair) {
                currentCookie = pair;
            }
        },
    });
    vi.stubGlobal('location', {protocol: options.protocol ?? 'http:'});
    vi.stubGlobal('window', {
        localStorage: {
            getItem: (key: string) => storage[key] ?? null,
            setItem: (key: string, value: string) => {
                if (options.throwOnSet) {
                    throw new Error('storage unavailable');
                }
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

    it('parses the compact cookie snapshot format', () => {
        const snapshot = parseRecentFilesCookieSnapshot(compactPayload({path: '/tmp/example.pdf'}));

        expect(snapshot).toEqual({
            recentFiles: [
                {
                    originalPath: '/tmp/example.pdf',
                    backend: 'browser',
                    fileName: 'example.pdf',
                    timestamp: 123,
                    fileSize: 456,
                    modifiedAt: 789,
                },
            ],
            hasSnapshot: true,
            truncated: false,
        });
    });

    it('keeps compact tuples without a modified-time token compatible', () => {
        const snapshot = parseRecentFilesCookieSnapshot(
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

    it('reads an explicit SSR cookie override without touching browser globals', () => {
        const snapshot = readBrowserRecentFilesSnapshot(compactPayload());

        expect(snapshot).toEqual({
            recentFiles: [
                {
                    originalPath: 'browser://documents/example',
                    backend: 'browser',
                    fileName: 'example.pdf',
                    timestamp: 123,
                    fileSize: 456,
                    modifiedAt: 789,
                },
            ],
            hasSnapshot: true,
            truncated: false,
        });
    });

    it('prefers canonical local storage over a stale or truncated SSR cookie mirror and repairs the cookie', () => {
        const localFiles = [makeRecentFile(2, 'newer.pdf'), makeRecentFile(1, 'older.pdf')];
        const browser = stubBrowserStorage({
            cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload({truncated: true}))}`,
            storage: {[BROWSER_RECENT_FILES_STORAGE_KEY]: JSON.stringify(localFiles)},
        });

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot.truncated).toBe(false);
        expect(snapshot.recentFiles.map((file) => file.fileName)).toEqual(['newer.pdf', 'older.pdf']);
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toEqual(localFiles);
        expect(browser.cookieWrites).toEqual([
            `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(serializeRecentFilesCookieSnapshot(localFiles))}; Path=/; Max-Age=${String(BROWSER_SSR_COOKIE_MAX_AGE_SECONDS)}; SameSite=Lax`,
        ]);
    });

    it('preserves truncation flag when backfilling the SSR cookie from a truncated local storage envelope', () => {
        const localFiles = [makeRecentFile(1, 'partial.pdf')];
        const browser = stubBrowserStorage({
            storage: {
                [BROWSER_RECENT_FILES_STORAGE_KEY]: JSON.stringify({
                    files: localFiles,
                    truncated: true,
                }),
            },
        });

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot.truncated).toBe(true);
        const writtenCookie = browser.cookieWrites[0] ?? '';
        const encodedValue = writtenCookie.split(';')[0]?.slice(`${RECENT_FILES_COOKIE_KEY}=`.length) ?? '';
        expect(parseRecentFilesCookieSnapshot(decodeURIComponent(encodedValue)).truncated).toBe(true);
    });

    it('does not treat valid JSON with the wrong storage shape as canonical', () => {
        stubBrowserStorage({storage: {[BROWSER_RECENT_FILES_STORAGE_KEY]: JSON.stringify({})}});

        expect(readBrowserRecentFilesSnapshot()).toEqual({
            recentFiles: [],
            hasSnapshot: false,
            truncated: false,
        });
    });

    it('seeds missing local storage from a cookie snapshot without expiring the cookie', () => {
        const browser = stubBrowserStorage({cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload())}`});

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.recentFiles[0]?.originalPath).toBe('browser://documents/example');
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toEqual(snapshot.recentFiles);
        expect(browser.cookieWrites).toEqual([]);
    });

    it('backfills the SSR cookie from local storage when the cookie is absent', () => {
        const localFiles = [makeRecentFile(1, 'Backfilled.pdf')];
        const browser = stubBrowserStorage({
            protocol: 'https:',
            storage: {[BROWSER_RECENT_FILES_STORAGE_KEY]: JSON.stringify(localFiles)},
        });

        const snapshot = readBrowserRecentFilesSnapshot();

        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.recentFiles[0]?.fileName).toBe('Backfilled.pdf');
        expect(browser.cookieWrites).toEqual([
            `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(serializeRecentFilesCookieSnapshot(localFiles))}; Path=/; Max-Age=${String(BROWSER_SSR_COOKIE_MAX_AGE_SECONDS)}; SameSite=Lax; Secure`,
        ]);
    });

    it('preserves truncated cookie snapshots without marking them complete', () => {
        const browser = stubBrowserStorage({cookie: `${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(compactPayload({truncated: true}))}`});

        const snapshot = readBrowserRecentFilesSnapshot();
        expect(snapshot.hasSnapshot).toBe(true);
        expect(snapshot.truncated).toBe(true);
        expect(snapshot.recentFiles).toHaveLength(1);
        expect(JSON.parse(browser.storage[BROWSER_RECENT_FILES_STORAGE_KEY] ?? 'null')).toMatchObject({
            truncated: true,
            files: snapshot.recentFiles,
        });
        expect(browser.cookieWrites).toEqual([]);
    });

    it('bounds serialized cookie snapshots to 3200 encoded bytes and marks truncation', () => {
        const longFiles = Array.from({length: 10}, (_, index) => makeRecentFile(index, `${'very-long-name-'.repeat(25)}${index}.pdf`));

        const serialized = serializeRecentFilesCookieSnapshot(longFiles);
        expect(encodeURIComponent(serialized).length).toBeLessThanOrEqual(3_200);

        const parsed = parseRecentFilesCookieSnapshot(serialized);
        expect(parsed.hasSnapshot).toBe(true);
        expect(parsed.truncated).toBe(true);
        expect(parsed.recentFiles.length).toBeGreaterThan(0);
        expect(parsed.recentFiles.length).toBeLessThan(longFiles.length);
    });

    it('serializes an empty list as a resolved empty SSR snapshot and skips redundant cookie writes', () => {
        const browser = stubBrowserStorage({protocol: 'http:'});
        const emptySerialized = serializeRecentFilesCookieSnapshot([]);
        expect(JSON.parse(emptySerialized)).toEqual({
            v: 1,
            t: false,
            f: [],
        });

        writeRecentFilesCookieSnapshot([]);
        writeRecentFilesCookieSnapshot([]);
        expect(browser.cookieWrites).toHaveLength(1);
        expect(browser.cookieWrites[0]).toContain(`${RECENT_FILES_COOKIE_KEY}=${encodeURIComponent(emptySerialized)}`);
    });

    it('keeps only the newest entry for each recent file path', () => {
        const snapshot = parseRecentFilesCookieSnapshot(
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
        const snapshot = parseRecentFilesCookieSnapshot(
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

        expect(snapshot.recentFiles).toEqual([
            {
                originalPath: 'browser://documents/known',
                backend: 'browser',
                fileName: 'known.pdf',
                timestamp: 2,
            },
        ]);
    });
});
