import { chmod, mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { resolveCliNativeToolPath } from '@scripts/scanCleanupCliAdapters';
import { createProductEnvWithoutPopplerOracle, resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

describe('external PDF oracle resolver and product PATH isolation', () => {
    it('rejects explicit overrides and PATH entries pointing into app-bundled Poppler resources', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'evb-oracle-reject-bundled-'));
        try {
            const fakeBundledBin = join(scratch, 'resources', 'poppler', 'darwin-arm64', 'bin');
            const fakeMacOsNativeBin = join(scratch, 'Contents', 'MacOS', 'native-tools', 'poppler', 'darwin-arm64', 'bin');
            const fakeAsarBin = join(scratch, 'app.asar.unpacked', 'poppler', 'bin');
            await mkdir(fakeBundledBin, { recursive: true });
            await mkdir(fakeMacOsNativeBin, { recursive: true });
            await mkdir(fakeAsarBin, { recursive: true });

            const toolName = process.platform === 'win32' ? 'pdftoppm.exe' : 'pdftoppm';
            const fakeBundledPdftoppm = join(fakeBundledBin, toolName);
            const fakeMacOsPdftoppm = join(fakeMacOsNativeBin, toolName);
            const fakeAsarPdftoppm = join(fakeAsarBin, toolName);
            for (const fakeTool of [fakeBundledPdftoppm, fakeMacOsPdftoppm, fakeAsarPdftoppm]) {
                await writeFile(fakeTool, '#!/bin/sh\nexit 0\n');
                if (process.platform !== 'win32') {
                    await chmod(fakeTool, 0o755);
                }
            }

            expect(() => resolveExternalPdfOracle('pdftoppm', { env: { EVB_PDFTOPPM_PATH: fakeBundledPdftoppm, PATH: '' } })).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() =>
                resolveExternalPdfOracle('pdftoppm', { env: { EVB_PDFTOPPM_PATH: fakeBundledPdftoppm, PATH: '' }, required: false }),
            ).toThrow(/EVB_PDFTOPPM_PATH.*app-bundled resources/u);
            expect(() => resolveExternalPdfOracle('pdftoppm', { env: { EVB_PDFTOPPM_PATH: fakeMacOsPdftoppm, PATH: '' } })).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() => resolveExternalPdfOracle('pdftoppm', { env: { EVB_PDFTOPPM_PATH: fakeAsarPdftoppm, PATH: '' } })).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() => resolveExternalPdfOracle('pdftoppm', { env: { PATH: fakeBundledBin } })).toThrow(/EVB_PDFTOPPM_PATH/u);
            expect(() => resolveCliNativeToolPath('pdftoppm', 'poppler', process.cwd(), fakeBundledPdftoppm)).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );

            if (process.platform !== 'win32') {
                const symlinkBin = join(scratch, 'external-symlink-bin');
                await mkdir(symlinkBin, { recursive: true });
                const symlinkedTool = join(symlinkBin, 'pdftoppm');
                await symlink(fakeBundledPdftoppm, symlinkedTool);
                expect(() => resolveExternalPdfOracle('pdftoppm', { env: { EVB_PDFTOPPM_PATH: symlinkedTool, PATH: '' } })).toThrow(
                    /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
                );
            }
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('strips Poppler oracle overrides and Poppler PATH directories from launched product environments', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'evb-oracle-isolate-'));
        try {
            const oracleDir = join(scratch, 'external-poppler-bin');
            const safeDir = join(scratch, 'safe-bin');
            await mkdir(oracleDir, { recursive: true });
            await mkdir(safeDir, { recursive: true });
            const fakePdftotext = join(oracleDir, process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext');
            await writeFile(fakePdftotext, '#!/bin/sh\nexit 0\n');
            if (process.platform !== 'win32') {
                await chmod(fakePdftotext, 0o755);
            }

            const driverEnv: NodeJS.ProcessEnv = {
                PATH: [oracleDir, safeDir].join(delimiter),
                EVB_PDFTOTEXT_PATH: fakePdftotext,
                EVB_PDFTOPPM_PATH: fakePdftotext,
                EVB_PDFIMAGES_PATH: fakePdftotext,
                EVB_PDFINFO_PATH: fakePdftotext,
                KEEP_ME: '1',
            };
            expect(resolveExternalPdfOracle('pdftotext', { env: driverEnv })).toBe(fakePdftotext);

            const productEnv = createProductEnvWithoutPopplerOracle(driverEnv, { shadowDirRoot: scratch });
            expect(productEnv.KEEP_ME).toBe('1');
            expect(productEnv.EVB_PDFTOTEXT_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFTOPPM_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFIMAGES_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFINFO_PATH).toBeUndefined();
            expect(productEnv.PATH).toBe(safeDir);
            expect(() => resolveExternalPdfOracle('pdftotext', { env: productEnv })).toThrow(/EVB_PDFTOTEXT_PATH/u);
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });
});
