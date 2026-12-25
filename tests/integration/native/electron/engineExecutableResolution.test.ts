import { join } from 'node:path';
import { expect, it } from 'vitest';
import { resolveNativeExecutable } from '@electron/native-tools/resolveNativeToolsBase';

const workDir = join('/', 'layouts');

it('resolves the desktop evb-engine executable in unpackaged and packaged resource layouts', () => {
    const binaryName = process.platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
    const platformArch = `${process.platform}-${process.arch}`;

    const devRoot = join(workDir, 'dev-resolution');
    const devResourcesMarker = join(devRoot, 'resources', 'pdf-page-ops');
    const devStageBin = join(devRoot, '.tmp', 'evb-engine', platformArch, 'bin', binaryName);
    const devExisting = new Set([devResourcesMarker, devStageBin]);
    expect(
        resolveNativeExecutable(join(devRoot, 'electron'), 'evb-engine', {
            exists: (candidate) => devExisting.has(candidate),
        }),
    ).toBe(devStageBin);

    const packagedRoot = join(workDir, 'packaged-app');
    const packagedResources = join(packagedRoot, 'Resources');
    const packagedBinDir =
        process.platform === 'darwin'
            ? join(packagedRoot, 'MacOS', 'native-tools', 'evb-engine', platformArch, 'bin')
            : join(packagedResources, 'evb-engine', platformArch, 'bin');
    const packagedBin = join(packagedBinDir, binaryName);
    const packagedExisting = new Set([packagedBin]);
    const originalResourcesPath = Object.getOwnPropertyDescriptor(process, 'resourcesPath');
    Object.defineProperty(process, 'resourcesPath', {
        configurable: true,
        value: packagedResources,
    });
    try {
        expect(
            resolveNativeExecutable(join(packagedResources, 'app.asar', 'dist-electron'), 'evb-engine', {
                exists: (candidate) => packagedExisting.has(candidate),
            }),
        ).toBe(packagedBin);
    } finally {
        if (originalResourcesPath) {
            Object.defineProperty(process, 'resourcesPath', originalResourcesPath);
        } else {
            Reflect.deleteProperty(process, 'resourcesPath');
        }
    }
});
