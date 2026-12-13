import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IAssertPackagedVersionModule {
    assertPackagedVersionConsistency: (options: {
        asarPath: string;
        expectedVersion?: string;
        asar?: { extractFile: (archive: string, filePath: string) => Buffer };
        infoPlistPath?: string;
    }) => {
        packageVersion: string;
        nuxtAppVersion: string;
        infoPlistVersion: string | null;
    };
    extractBakedNuxtAppVersion: (html: string) => string | null;
    extractMacInfoPlistVersion: (plistXml: string) => string | null;
}

async function loadModule(): Promise<IAssertPackagedVersionModule> {
    return import(pathToFileURL(path.resolve(process.cwd(), 'scripts/release/assert-packaged-version.mjs')).href);
}

function createFakeAsar(entries: Record<string, string>) {
    const normalized = new Map(Object.entries(entries).map(([key, value]) => [path.normalize(key), value]));
    return {
        extractFile(_archive: string, filePath: string) {
            const content = normalized.get(path.normalize(filePath));
            if (content === undefined) {
                throw new Error(`Missing ASAR entry: ${filePath}`);
            }
            return Buffer.from(content, 'utf8');
        },
    };
}

const ELECTRON_HTML = (version: string) =>
    `<!doctype html><script>window.__NUXT__={};window.__NUXT__.config={public:{appVersion:"${version}",sentry:{dsn:""}}}</script>`;

const MAC_PLIST = (version: string) =>
    `<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>${version}</string></dict></plist>`;

describe('assert-packaged-version', () => {
    it('passes when app.asar/package.json, baked Nuxt appVersion, and macOS Info.plist agree', async () => {
        const { assertPackagedVersionConsistency } = await loadModule();
        const root = await mkdtemp(path.join(tmpdir(), 'evb-packaged-version-ok-'));
        const contentsDir = path.join(root, 'EVB Viewer.app', 'Contents');
        const asarPath = path.join(contentsDir, 'Resources', 'app.asar');
        const infoPlistPath = path.join(contentsDir, 'Info.plist');
        try {
            await mkdir(path.dirname(asarPath), { recursive: true });
            await writeFile(infoPlistPath, MAC_PLIST('0.1.586'), 'utf8');

            const verified = assertPackagedVersionConsistency({
                asarPath,
                expectedVersion: '0.1.586',
                asar: createFakeAsar({
                    'package.json': JSON.stringify({ version: '0.1.586' }),
                    'nuxt-output/public/electron/index.html': ELECTRON_HTML('0.1.586'),
                }),
            });

            expect(verified).toEqual({
                packageVersion: '0.1.586',
                nuxtAppVersion: '0.1.586',
                infoPlistVersion: '0.1.586',
            });
        } finally {
            await rm(root, { recursive: true, force: true });
        }
    });

    it('fails when baked Nuxt renderer appVersion disagrees with app.asar/package.json', async () => {
        const { assertPackagedVersionConsistency } = await loadModule();

        expect(() =>
            assertPackagedVersionConsistency({
                asarPath: '/tmp/fake/resources/app.asar',
                asar: createFakeAsar({
                    'package.json': JSON.stringify({ version: '0.1.586' }),
                    'nuxt-output/public/electron/index.html': ELECTRON_HTML('0.1.459'),
                }),
            }),
        ).toThrow(
            /Packaged version mismatch: app\.asar\/package\.json is 0\.1\.586, but nuxt-output\/public\/electron\/index\.html was built for 0\.1\.459/u,
        );
    });

    it('fails when macOS Info.plist CFBundleShortVersionString disagrees with app.asar/package.json', async () => {
        const { assertPackagedVersionConsistency } = await loadModule();
        const root = await mkdtemp(path.join(tmpdir(), 'evb-packaged-version-plist-'));
        const contentsDir = path.join(root, 'EVB Viewer.app', 'Contents');
        const asarPath = path.join(contentsDir, 'Resources', 'app.asar');
        const infoPlistPath = path.join(contentsDir, 'Info.plist');
        try {
            await mkdir(path.dirname(asarPath), { recursive: true });
            await writeFile(infoPlistPath, MAC_PLIST('0.1.459'), 'utf8');

            expect(() =>
                assertPackagedVersionConsistency({
                    asarPath,
                    expectedVersion: '0.1.586',
                    asar: createFakeAsar({
                        'package.json': JSON.stringify({ version: '0.1.586' }),
                        'nuxt-output/public/electron/index.html': ELECTRON_HTML('0.1.586'),
                    }),
                }),
            ).toThrow(/CFBundleShortVersionString is 0\.1\.459; expected 0\.1\.586/u);
        } finally {
            await rm(root, { recursive: true, force: true });
        }
    });

    it('fails when app.asar/package.json disagrees with expectedVersion', async () => {
        const { assertPackagedVersionConsistency } = await loadModule();

        expect(() =>
            assertPackagedVersionConsistency({
                asarPath: '/tmp/fake/resources/app.asar',
                expectedVersion: '0.1.586',
                asar: createFakeAsar({
                    'package.json': JSON.stringify({ version: '0.1.459' }),
                    'nuxt-output/public/electron/index.html': ELECTRON_HTML('0.1.459'),
                }),
            }),
        ).toThrow(/Packaged app version is 0\.1\.459; expected 0\.1\.586/u);
    });
});
