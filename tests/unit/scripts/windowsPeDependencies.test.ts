import { copyFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';
import { createTestTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';

interface IWindowsPeDependenciesModule {
    verifyWindowsPeDependencies: (options: { allowedMachines: string[]; files: string[]; systemDllPattern: RegExp }) => string[];
}

const { verifyWindowsPeDependencies } = (await import(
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
});
