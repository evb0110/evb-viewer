import { copyFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';
import { createTestTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';

interface IWindowsPeDependenciesModule {
    bundleWindowsMsvcRuntime: (options: {
        directories: string[];
        sourceDirectories: Partial<Record<keyof typeof machineCodes, string>>;
    }) => string[];
    verifyWindowsPeDependencies: (options: { allowedMachines: string[]; files: string[]; systemDllPattern: RegExp }) => string[];
}

const { bundleWindowsMsvcRuntime, verifyWindowsPeDependencies } = (await import(
    pathToFileURL(join(process.cwd(), 'scripts/release/windows-pe-dependencies.mjs')).href
)) as IWindowsPeDependenciesModule;

const machineCodes = {
    arm64: 0xaa64,
    ia32: 0x014c,
    x64: 0x8664,
};

function createPeFixture(
    machine: keyof typeof machineCodes,
    imports: string[],
    /** major * 100 + minor, as the module reports it */
    linkerVersion = 1444,
    fileVersion?: number,
) {
    const buffer = Buffer.alloc(4096);
    const peOffset = 0x80;
    const optionalHeaderOffset = peOffset + 24;
    const sectionHeaderOffset = optionalHeaderOffset + 0xf0;
    const sectionRawOffset = 0x200;
    const sectionVirtualAddress = 0x1000;
    const importDirectoryRva = imports.length > 0 ? sectionVirtualAddress : 0;
    const importDirectorySize = imports.length > 0 ? (imports.length + 1) * 20 : 0;

    buffer.write('MZ', 0, 'ascii');
    buffer.writeUInt32LE(peOffset, 0x3c);
    buffer.write('PE\u0000\u0000', peOffset, 'ascii');
    buffer.writeUInt16LE(machineCodes[machine], peOffset + 4);
    buffer.writeUInt16LE(1, peOffset + 6);
    buffer.writeUInt16LE(0xf0, peOffset + 20);

    buffer.writeUInt16LE(0x20b, optionalHeaderOffset);
    buffer.writeUInt8(Math.floor(linkerVersion / 100), optionalHeaderOffset + 2);
    buffer.writeUInt8(linkerVersion % 100, optionalHeaderOffset + 3);
    buffer.writeUInt32LE(0x200, optionalHeaderOffset + 60);
    buffer.writeUInt32LE(16, optionalHeaderOffset + 108);
    buffer.writeUInt32LE(importDirectoryRva, optionalHeaderOffset + 120);
    buffer.writeUInt32LE(importDirectorySize, optionalHeaderOffset + 124);

    buffer.write('.rdata\u0000\u0000', sectionHeaderOffset, 'ascii');
    buffer.writeUInt32LE(0x1000, sectionHeaderOffset + 8);
    buffer.writeUInt32LE(sectionVirtualAddress, sectionHeaderOffset + 12);
    buffer.writeUInt32LE(0x1000, sectionHeaderOffset + 16);
    buffer.writeUInt32LE(sectionRawOffset, sectionHeaderOffset + 20);

    let nameOffset = sectionRawOffset + 0x100;
    for (const [index, importName] of imports.entries()) {
        const descriptorOffset = sectionRawOffset + index * 20;
        const nameRva = sectionVirtualAddress + (nameOffset - sectionRawOffset);
        buffer.writeUInt32LE(nameRva, descriptorOffset + 12);
        buffer.writeUInt32LE(0x2000 + index * 8, descriptorOffset + 16);
        buffer.write(`${importName}\u0000`, nameOffset, 'ascii');
        nameOffset += importName.length + 1;
    }

    if (fileVersion !== undefined) {
        const fixedFileInfoOffset = 0x800;
        buffer.writeUInt32LE(0xfeef04bd, fixedFileInfoOffset);
        buffer.writeUInt32LE((Math.floor(fileVersion / 100) << 16) | (fileVersion % 100), fixedFileInfoOffset + 8);
    }

    const fixturePath = join(createTestTemporaryDirectorySync('evb-pe-fixture-'), `${machine}.dll`);
    writeFileSync(fixturePath, buffer);
    return fixturePath;
}

function createPeFile(
    filePath: string,
    machine: keyof typeof machineCodes,
    imports: string[],
    linkerVersion?: number,
    fileVersion?: number,
) {
    copyFileSync(createPeFixture(machine, imports, linkerVersion, fileVersion), filePath);
    return filePath;
}

describe('Windows PE dependency helpers', () => {
    it('does not satisfy an import with a DLL bundled beside another tool', () => {
        const toolPath = createPeFixture('arm64', ['custom-runtime.dll']);
        const siblingToolDirectory = createTestTemporaryDirectorySync('evb-pe-other-tool-');
        const misplacedDllPath = join(siblingToolDirectory, 'custom-runtime.dll');
        copyFileSync(createPeFixture('arm64', []), misplacedDllPath);

        expect(
            verifyWindowsPeDependencies({
                allowedMachines: ['arm64'],
                files: [toolPath, misplacedDllPath],
                systemDllPattern: /^kernel32\.dll$/iu,
            }),
        ).toEqual([expect.stringContaining('Missing bundled DLL dependency "custom-runtime.dll"')]);
    });

    it('reports missing bundled DLLs and architecture mismatches', () => {
        const toolPath = createPeFixture('x64', ['custom-runtime.dll']);

        expect(
            verifyWindowsPeDependencies({
                allowedMachines: ['arm64'],
                files: [toolPath],
                systemDllPattern: /^kernel32\.dll$/iu,
            }),
        ).toEqual([
            expect.stringContaining('expected one of arm64, got x64'),
            expect.stringContaining('Missing bundled DLL dependency "custom-runtime.dll"'),
        ]);
    });

    it('bundles the imported Visual C++ runtime and its own runtime imports into each tool directory', () => {
        const sourceDirectory = createTestTemporaryDirectorySync('evb-pe-system32-');
        // The 14.51 runtime release is itself linked by the 14.50 toolset.
        createPeFile(join(sourceDirectory, 'msvcp140.dll'), 'x64', ['KERNEL32.dll', 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll'], 1450, 1451);
        createPeFile(join(sourceDirectory, 'vcruntime140.dll'), 'x64', ['KERNEL32.dll'], 1451);
        createPeFile(join(sourceDirectory, 'vcruntime140_1.dll'), 'x64', ['VCRUNTIME140.dll'], 1451);
        createPeFile(join(sourceDirectory, 'concrt140.dll'), 'x64', [], 1451);
        const launcherBin = createTestTemporaryDirectorySync('evb-pe-launcher-');
        createPeFile(join(launcherBin, 'evb-windows-job-launcher.exe'), 'x64', ['KERNEL32.dll', 'MSVCP140.dll'], 1451);
        const helperBin = createTestTemporaryDirectorySync('evb-pe-helper-');
        createPeFile(join(helperBin, 'helper.exe'), 'x64', ['VCRUNTIME140.dll'], 1444);
        createPeFile(join(helperBin, 'vcruntime140.dll'), 'x64', [], 1444);

        bundleWindowsMsvcRuntime({
            directories: [launcherBin, helperBin],
            sourceDirectories: { x64: sourceDirectory },
        });

        expect(readdirSync(launcherBin).sort()).toEqual([
            'evb-windows-job-launcher.exe',
            'msvcp140.dll',
            'vcruntime140.dll',
            'vcruntime140_1.dll',
        ]);
        expect(
            bundleWindowsMsvcRuntime({
                directories: [helperBin],
                sourceDirectories: {},
            }),
        ).toEqual([]);
        expect(readdirSync(helperBin).sort()).toEqual(['helper.exe', 'vcruntime140.dll']);
        expect(
            verifyWindowsPeDependencies({
                allowedMachines: ['x64'],
                files: readdirSync(launcherBin).map((name) => join(launcherBin, name)),
                systemDllPattern: /^kernel32\.dll$/iu,
            }),
        ).toEqual([]);
    });

    it("refuses to bundle a host runtime older than a tool's toolset or of another architecture", () => {
        const sourceDirectory = createTestTemporaryDirectorySync('evb-pe-system32-');
        createPeFile(join(sourceDirectory, 'vcruntime140.dll'), 'x64', [], 1444);
        const toolBin = createTestTemporaryDirectorySync('evb-pe-tesseract-');
        createPeFile(join(toolBin, 'tesseract.exe'), 'x64', ['VCRUNTIME140.dll'], 1451);

        expect(() =>
            bundleWindowsMsvcRuntime({
                directories: [toolBin],
                sourceDirectories: { x64: sourceDirectory },
            }),
        ).toThrow(/vcruntime140\.dll 14\.44 is older than the MSVC 14\.51 toolset/u);
        const arm64ToolBin = createTestTemporaryDirectorySync('evb-pe-arm64-');
        createPeFile(join(arm64ToolBin, 'tesseract.exe'), 'arm64', ['VCRUNTIME140.dll'], 1444);
        expect(() =>
            bundleWindowsMsvcRuntime({
                directories: [arm64ToolBin],
                sourceDirectories: { arm64: sourceDirectory },
            }),
        ).toThrow(/vcruntime140\.dll is x64; .* needs arm64/u);
    });
});
