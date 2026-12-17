import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs';
import { chmod, copyFile, stat, unlink, writeFile } from 'fs/promises';
import { join } from 'path';
import { tmpdir } from 'os';
import type { THostResourceTier } from '@contracts/hostResourceProfile';

const mocks = vi.hoisted(() => ({
    analyzePdfConformanceFile: vi.fn(),
    validatePdfFile: vi.fn(),
    runNativeToolCommand: vi.fn(),
    atomicReplace: vi.fn(),
    makeSiblingTempPath: vi.fn((targetPath: string) => `${targetPath}.optimized`),
    hostTier: 'high' as THostResourceTier,
}));

vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    analyzePdfConformanceFile: (...args: unknown[]) => mocks.analyzePdfConformanceFile(...args),
    validatePdfFile: (...args: unknown[]) => mocks.validatePdfFile(...args),
}));
vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: (...args: unknown[]) => mocks.runNativeToolCommand(...args),
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => mocks.runNativeToolCommand('/native/qpdf', command, options),
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    }),
}));
vi.mock('@electron/utils/atomicReplace', () => ({
    atomicReplace: (...args: unknown[]) => mocks.atomicReplace(...args),
    makeSiblingTempPath: (...args: [string]) => mocks.makeSiblingTempPath(...args),
}));
vi.mock('@electron/resources/hostResourceProfile', () => ({ getHostResourceProfileSnapshot: () => ({ tier: mocks.hostTier }) }));

describe('pdfSaveAsOptimization', () => {
    let tempRoot = '';

    beforeEach(() => {
        vi.clearAllMocks();
        tempRoot = mkdtempSync(join(tmpdir(), 'evb-pdf-save-as-optimization-test-'));
        mocks.hostTier = 'high';
        mocks.analyzePdfConformanceFile.mockResolvedValue({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
            canIncrementalSave: true,
            saveRestrictions: [],
        });
        mocks.validatePdfFile.mockResolvedValue({
            isValid: true,
            tool: 'native',
            errors: [],
            warnings: [],
        });
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            await copyFile(sourcePath, targetPath);
            await unlink(sourcePath);
        });
    });

    afterEach(() => {
        rmSync(tempRoot, {
            force: true,
            recursive: true,
        });
    });

    it('keeps valid qpdf output and replaces the temp PDF', async () => {
        const tempPath = join(tempRoot, 'document.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'original-pdf');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'small');
        });
        const { optimizePdfForSaveAs } = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, { optimizeLossless: true })).resolves.toMatchObject({ isValid: true });

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            { command: 'lossless-rewrite', inputPath: tempPath, outputPath: optimizedPath },
            expect.objectContaining({ commandLabel: 'qpdf(save-as-optimize)' }),
        );
        expect(mocks.validatePdfFile).toHaveBeenCalledWith(optimizedPath, {});
        expect(mocks.atomicReplace).toHaveBeenCalledWith(optimizedPath, tempPath);
        expect(readFileSyncUtf8(tempPath)).toBe('small');
        expect(existsSync(optimizedPath)).toBe(false);
    });

    it('discards smaller qpdf output that fails its full check', async () => {
        const tempPath = join(tempRoot, 'document.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'original-pdf');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'small');
        });
        mocks.validatePdfFile.mockResolvedValueOnce({
            isValid: false,
            tool: 'native',
            errors: ['damaged'],
            warnings: [],
        });
        const { optimizePdfForSaveAs } = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, { optimizeLossless: true })).resolves.toBeNull();

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(readFileSyncUtf8(tempPath)).toBe('original-pdf');
        expect(existsSync(optimizedPath)).toBe(false);
    });

    it('writes Save As optimization to outputPath without mutating the live source file', async () => {
        const sourcePath = join(tempRoot, 'live-source.pdf');
        const outputPath = join(tempRoot, 'staged-output.pdf');
        const optimizedPath = `${outputPath}.optimized`;
        writeFileSync(sourcePath, 'live-original-pdf-bytes');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'smaller');
        });
        const { optimizePdfForSaveAs } = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(sourcePath, { optimizeLossless: true }, { outputPath })).resolves.toMatchObject({
            isValid: true,
        });

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            { command: 'lossless-rewrite', inputPath: sourcePath, outputPath: optimizedPath },
            expect.objectContaining({ commandLabel: 'qpdf(save-as-optimize)' }),
        );
        expect(mocks.atomicReplace).toHaveBeenCalledWith(optimizedPath, outputPath);
        expect(readFileSyncUtf8(sourcePath)).toBe('live-original-pdf-bytes');
        expect(readFileSyncUtf8(outputPath)).toBe('smaller');
    });

    it('skips PDFs where rewriting can alter document semantics', async () => {
        const tempPath = join(tempRoot, 'signed.pdf');
        writeFileSync(tempPath, 'signed-pdf');
        mocks.analyzePdfConformanceFile.mockResolvedValue({
            isSigned: true,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
            canIncrementalSave: false,
            saveRestrictions: ['signed'],
        });
        const { optimizePdfForSaveAs } = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, { optimizeLossless: true })).resolves.toBeNull();

        expect(mocks.runNativeToolCommand).not.toHaveBeenCalled();
        expect(readFileSyncUtf8(tempPath)).toBe('signed-pdf');
    });

    it.runIf(process.platform !== 'win32')('clamps qpdf output mode to 0600 when optimizing from an owner-only working copy', async () => {
        const sourcePath = join(tempRoot, 'owner-only-source.pdf');
        const outputPath = join(tempRoot, 'optimized-target.pdf');
        const optimizedPath = `${outputPath}.optimized`;
        writeFileSync(sourcePath, 'original-owner-only-pdf');
        await chmod(sourcePath, 0o600);
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'small');
            await chmod(optimizedPath, 0o644);
        });
        const { optimizePdfForSaveAs } = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(sourcePath, { optimizeLossless: true }, { outputPath })).resolves.toMatchObject({
            isValid: true,
        });
        expect((await stat(outputPath)).mode & 0o777).toBe(0o600);
    });
});

function readFileSyncUtf8(path: string) {
    return readFileSync(path, 'utf8');
}
