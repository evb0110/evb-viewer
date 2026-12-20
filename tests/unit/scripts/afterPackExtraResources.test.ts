import { createRequire } from 'node:module';
import { chmod, mkdir, mkdtemp, rm, readFile, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { getErrorMessage } from '@contracts/getErrorMessage';

type TRequiredExtraResourceType = 'directory' | 'file';

interface IAfterPackContext {
    appOutDir: string;
    arch: number | string;
    electronPlatformName: string;
    packager: {
        appInfo: { productFilename: string };
        getResourcesDir: (appOutDir: string) => string;
    };
}

interface IRequiredExtraResource {
    label: string;
    packagedEntries?: Array<{
        label: string;
        relativePath: string;
        type: TRequiredExtraResourceType;
    }>;
    sourcePath: string;
    stagedPath: string;
    tag: string;
    type: TRequiredExtraResourceType;
}

interface IAfterPackModule {
    installMacIcons: (source: string, resources: string) => void;
    moveMacNativeToolResources: (context: IAfterPackContext) => void;
    makeTreeOwnerWritable: (rootPath: string) => void;
    configureWindowsNsisArchiveFilter: (context: IAfterPackContext) => void;
    pruneChromiumLocales: (context: IAfterPackContext) => void;
    removeNativeBuildReceipts: (context: IAfterPackContext) => void;
    assertRequiredExtraResources: (
        context: IAfterPackContext,
        options?: {
            projectRoot?: string;
            resourcesDir?: string;
        },
    ) => void;
    requiredExtraResourcesForContext: (
        context: IAfterPackContext,
        options?: {
            projectRoot?: string;
            resourcesDir?: string;
        },
    ) => IRequiredExtraResource[];
}

const requireScript = createRequire(import.meta.url);
const {
    assertRequiredExtraResources,
    configureWindowsNsisArchiveFilter,
    installMacIcons,
    makeTreeOwnerWritable,
    moveMacNativeToolResources,
    pruneChromiumLocales,
    requiredExtraResourcesForContext,
} = requireScript(path.join(process.cwd(), 'scripts/afterPack.cjs')) as IAfterPackModule;

function createContext(platform: string, arch: string, resourcesDir: string): IAfterPackContext {
    return {
        appOutDir: path.dirname(resourcesDir),
        arch,
        electronPlatformName: platform,
        packager: {
            appInfo: { productFilename: 'EVB Viewer' },
            getResourcesDir: () => resourcesDir,
        },
    };
}

async function createRequiredPath(filePath: string, type: TRequiredExtraResourceType) {
    if (type === 'file') {
        await mkdir(path.dirname(filePath), { recursive: true });
        await writeFile(filePath, 'fixture', 'utf8');
        return;
    }

    await mkdir(filePath, { recursive: true });
}

async function createRequiredPaths(entries: IRequiredExtraResource[], side: 'source' | 'staged') {
    await Promise.all(
        entries.map(async (entry) => {
            const rootPath = side === 'source' ? entry.sourcePath : entry.stagedPath;
            await createRequiredPath(rootPath, entry.type);
            for (const packagedEntry of entry.packagedEntries ?? []) {
                await createRequiredPath(path.join(rootPath, packagedEntry.relativePath), packagedEntry.type);
            }
        }),
    );
}

function captureErrorMessage(action: () => void) {
    try {
        action();
    } catch (error: unknown) {
        return getErrorMessage(error);
    }

    throw new Error('Expected action to throw');
}

describe('afterPack extraResources preflight', () => {
    it.runIf(process.platform === 'darwin')('replaces stale Dock artwork with the full-size Mac icon', async () => {
        const resources = await mkdtemp(path.join(tmpdir(), 'evb-dock-'));
        try {
            const source = path.resolve('resources/icon.icns');
            const png = path.join(resources, 'icon.png');
            await writeFile(png, await readFile('resources/icon.png'));
            installMacIcons(source, resources);
            expect((await readFile(path.join(resources, 'icon.icns'))).equals(await readFile(source))).toBe(true);
            const image = await readFile(png);
            expect(image.toString('ascii', 1, 4)).toBe('PNG');
            expect([image.readUInt32BE(16), image.readUInt32BE(20)]).toEqual([1024, 1024]);
        } finally {
            await rm(resources, { recursive: true, force: true });
        }
    });

    it('keeps macOS runtime data in Resources while moving code to MacOS', async () => {
        const root = await mkdtemp(path.join(tmpdir(), 'evb-mac-native-data-'));
        const app = path.join(root, 'EVB Viewer.app');
        const resources = path.join(app, 'Contents', 'Resources');
        const source = path.join(resources, 'pdf-print-dialog', 'darwin-arm64');
        const destination = path.join(app, 'Contents', 'MacOS', 'native-tools', 'pdf-print-dialog', 'darwin-arm64');
        const context = createContext('darwin', 'arm64', resources);
        context.appOutDir = root;
        try {
            for (const relative of ['bin/pdf-print-dialog', 'lib/libhelper.dylib', 'share/helper/metadata.txt']) {
                await createRequiredPath(path.join(source, relative), 'file');
            }
            moveMacNativeToolResources(context);
            expect(await readFile(path.join(destination, 'bin/pdf-print-dialog'), 'utf8')).toBe('fixture');
            expect(await readFile(path.join(destination, 'lib/libhelper.dylib'), 'utf8')).toBe('fixture');
            expect(await readFile(path.join(source, 'share/helper/metadata.txt'), 'utf8')).toBe('fixture');
            await expect(stat(path.join(destination, 'share'))).rejects.toMatchObject({ code: 'ENOENT' });
            await expect(stat(path.join(source, 'bin'))).rejects.toMatchObject({ code: 'ENOENT' });
            // A second pass over the packed app keeps the moved code.
            moveMacNativeToolResources(context);
            expect(await readFile(path.join(destination, 'bin/pdf-print-dialog'), 'utf8')).toBe('fixture');
            expect(await readFile(path.join(source, 'share/helper/metadata.txt'), 'utf8')).toBe('fixture');
        } finally {
            await rm(root, {
                recursive: true,
                force: true,
            });
        }
    });

    it('forces the Nsis7z-compatible filter for Windows packaging', () => {
        const previousFilter = process.env.ELECTRON_BUILDER_7Z_FILTER;

        try {
            delete process.env.ELECTRON_BUILDER_7Z_FILTER;
            configureWindowsNsisArchiveFilter(createContext('win32', 'arm64', '/tmp/resources'));
            expect(process.env.ELECTRON_BUILDER_7Z_FILTER).toBe('BCJ');

            process.env.ELECTRON_BUILDER_7Z_FILTER = 'BCJ2';
            configureWindowsNsisArchiveFilter(createContext('win32', 'x64', '/tmp/resources'));
            expect(process.env.ELECTRON_BUILDER_7Z_FILTER).toBe('BCJ');

            process.env.ELECTRON_BUILDER_7Z_FILTER = 'BCJ2';
            configureWindowsNsisArchiveFilter(createContext('linux', 'arm64', '/tmp/resources'));
            expect(process.env.ELECTRON_BUILDER_7Z_FILTER).toBe('BCJ2');
        } finally {
            if (previousFilter === undefined) {
                delete process.env.ELECTRON_BUILDER_7Z_FILTER;
            } else {
                process.env.ELECTRON_BUILDER_7Z_FILTER = previousFilter;
            }
        }
    });

    it.each([
        {
            platform: 'darwin',
            retained: ['de', 'en', 'es', 'fr', 'it', 'nl', 'pt_BR', 'pt_PT', 'ru'],
            removed: 'ja',
        },
    ])('prunes Chromium locales to the nine supported product locales on $platform', async (fixture) => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-after-pack-locales-'));
        const resourcesDir =
            fixture.platform === 'darwin'
                ? path.join(tempRoot, 'EVB Viewer.app', 'Contents', 'Resources')
                : path.join(tempRoot, 'resources');
        const context = createContext(fixture.platform, 'arm64', resourcesDir);
        context.appOutDir = tempRoot;
        const localeRoot =
            fixture.platform === 'darwin'
                ? path.join(
                      tempRoot,
                      'EVB Viewer.app',
                      'Contents',
                      'Frameworks',
                      'Electron Framework.framework',
                      'Versions',
                      'A',
                      'Resources',
                  )
                : path.join(tempRoot, 'locales');

        try {
            for (const locale of [...fixture.retained, fixture.removed, ...(fixture.platform === 'darwin' ? ['en_FEMININE'] : [])]) {
                const localePath =
                    fixture.platform === 'darwin'
                        ? path.join(localeRoot, `${locale}.lproj`, 'locale.pak')
                        : path.join(localeRoot, `${locale}.pak`);
                await mkdir(path.dirname(localePath), { recursive: true });
                await writeFile(localePath, locale, 'utf8');
            }

            pruneChromiumLocales(context);

            for (const locale of fixture.retained) {
                const localePath =
                    fixture.platform === 'darwin'
                        ? path.join(localeRoot, `${locale}.lproj`, 'locale.pak')
                        : path.join(localeRoot, `${locale}.pak`);
                await expect(stat(localePath)).resolves.toBeDefined();
            }
            if (fixture.platform === 'darwin') {
                await expect(stat(path.join(localeRoot, 'en_FEMININE.lproj', 'locale.pak'))).resolves.toBeDefined();
            }
            const removedPath =
                fixture.platform === 'darwin'
                    ? path.join(localeRoot, `${fixture.removed}.lproj`)
                    : path.join(localeRoot, `${fixture.removed}.pak`);
            await expect(stat(removedPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('makes read-only updater payloads owner-writable without dropping executable bits', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-after-pack-permissions-'));
        const readOnlyDirectoryPath = path.join(tempRoot, 'read-only');
        const binaryPath = path.join(tempRoot, 'bin', 'qpdf');
        const libraryPath = path.join(tempRoot, 'lib', 'libqpdf.dylib');

        try {
            await mkdir(path.dirname(binaryPath), { recursive: true });
            await mkdir(path.dirname(libraryPath), { recursive: true });
            await writeFile(binaryPath, 'binary');
            await writeFile(libraryPath, 'library');
            await mkdir(readOnlyDirectoryPath);
            await chmod(binaryPath, 0o555);
            await chmod(libraryPath, 0o444);
            await chmod(readOnlyDirectoryPath, 0o555);

            makeTreeOwnerWritable(tempRoot);

            // Windows chmod exposes only the writable bit, without POSIX execute modes.
            expect((await stat(binaryPath)).mode & 0o777).toBe(process.platform === 'win32' ? 0o666 : 0o755);
            expect((await stat(libraryPath)).mode & 0o777).toBe(process.platform === 'win32' ? 0o666 : 0o644);
            expect((await stat(readOnlyDirectoryPath)).mode & 0o777).toBe(process.platform === 'win32' ? 0o666 : 0o755);
        } finally {
            await chmod(tempRoot, 0o700).catch(() => undefined);
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('also fails when electron-builder did not stage a required source', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-after-pack-extra-resources-'));
        const resourcesDir = path.join(tempRoot, 'app-out', 'resources');
        const context = createContext('win32', 'arm64', resourcesDir);
        const entries = requiredExtraResourcesForContext(context, { projectRoot: tempRoot });

        try {
            await createRequiredPaths(entries, 'source');

            const message = captureErrorMessage(() => assertRequiredExtraResources(context, { projectRoot: tempRoot }));

            expect(message).toContain(
                `packaged Windows native process Job Object launcher (win32-arm64): ${path.join(resourcesDir, 'windows-job-launcher', 'win32-arm64')}`,
            );

            await createRequiredPaths(entries, 'staged');

            expect(() => assertRequiredExtraResources(context, { projectRoot: tempRoot })).not.toThrow();

            const launcher = entries.find((entry) => entry.label.startsWith('Windows native process Job Object launcher'))!;
            const launcherBinary = launcher.packagedEntries?.find((entry) => entry.label === 'evb-windows-job-launcher binary');
            expect(launcherBinary).toBeDefined();
            await writeFile(path.join(launcher.stagedPath, launcherBinary!.relativePath), 'stale-binary', 'utf8');
            const mismatchMessage = captureErrorMessage(() => assertRequiredExtraResources(context, { projectRoot: tempRoot }));
            expect(mismatchMessage).toContain('packaged evb-windows-job-launcher binary differs from staged build');
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});
