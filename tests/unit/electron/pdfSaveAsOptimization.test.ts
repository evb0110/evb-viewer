import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {existsSync, mkdtempSync, readFileSync, rmSync, truncateSync, writeFileSync} from 'fs';
import {chmod, copyFile, stat, unlink, writeFile} from 'fs/promises';
import {join} from 'path';
import {tmpdir} from 'os';
import type {THostResourceTier} from '@contracts/hostResourceProfile';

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
vi.mock('@electron/resources/hostResourceProfile', () => ({getHostResourceProfileSnapshot: () => ({tier: mocks.hostTier})}));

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
            tool: 'qpdf',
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

    it('skips automatic save optimization for small PDFs', async () => {
        const tempPath = join(tempRoot, 'document.pdf');
        writeFileSync(tempPath, 'original-pdf');
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath)).resolves.toBeNull();

        expect(mocks.runNativeToolCommand).not.toHaveBeenCalled();
        expect(readFileSyncUtf8(tempPath)).toBe('original-pdf');
    });

    it('keeps valid qpdf output and replaces the temp PDF', async () => {
        const tempPath = join(tempRoot, 'document.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'original-pdf');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'small');
        });
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, {optimizeLossless: true})).resolves.toMatchObject({isValid: true});

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            {command: 'lossless-rewrite', inputPath: tempPath, outputPath: optimizedPath},
            expect.objectContaining({commandLabel: 'qpdf(save-as-optimize)'}),
        );
        expect(mocks.validatePdfFile).toHaveBeenCalledWith(optimizedPath, {});
        expect(mocks.atomicReplace).toHaveBeenCalledWith(optimizedPath, tempPath);
        expect(readFileSyncUtf8(tempPath)).toBe('small');
        expect(existsSync(optimizedPath)).toBe(false);
    });

    it('discards valid qpdf output when it is not smaller', async () => {
        const tempPath = join(tempRoot, 'document.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'tiny');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'larger-pdf');
        });
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, {optimizeLossless: true})).resolves.toBeNull();

        expect(mocks.validatePdfFile).not.toHaveBeenCalled();
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(readFileSyncUtf8(tempPath)).toBe('tiny');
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
            tool: 'qpdf',
            errors: ['damaged'],
            warnings: [],
        });
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, {optimizeLossless: true})).resolves.toBeNull();

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(readFileSyncUtf8(tempPath)).toBe('original-pdf');
        expect(existsSync(optimizedPath)).toBe(false);
    });

    it('automatically optimizes large PDFs on save', async () => {
        const tempPath = join(tempRoot, 'large.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'large-pdf');
        truncateSync(tempPath, 64 * 1024 * 1024 + 1);
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'linearized-pdf');
        });
        const {optimizeLargePdfForOrdinarySave} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizeLargePdfForOrdinarySave(tempPath)).resolves.toMatchObject({isValid: true});

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            expect.objectContaining({command: 'lossless-rewrite'}),
            expect.objectContaining({commandLabel: 'qpdf(save-optimize-large)'}),
        );
        expect(readFileSyncUtf8(tempPath)).toBe('linearized-pdf');
    });

    it('skips automatic ordinary-save optimization on the authoritative low tier', async () => {
        const tempPath = join(tempRoot, 'large-low-tier.pdf');
        writeFileSync(tempPath, 'large-pdf');
        truncateSync(tempPath, 64 * 1024 * 1024 + 1);
        mocks.hostTier = 'low';
        const {optimizeLargePdfForOrdinarySave} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizeLargePdfForOrdinarySave(tempPath)).resolves.toBeNull();

        expect(mocks.analyzePdfConformanceFile).not.toHaveBeenCalled();
        expect(mocks.runNativeToolCommand).not.toHaveBeenCalled();
    });

    it('skips automatic Save As optimization on the low tier unless explicitly requested', async () => {
        const tempPath = join(tempRoot, 'large-save-as-low-tier.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'large-pdf');
        truncateSync(tempPath, 64 * 1024 * 1024 + 1);
        mocks.hostTier = 'low';
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'linearized-pdf');
        });
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath)).resolves.toBeNull();
        expect(mocks.analyzePdfConformanceFile).not.toHaveBeenCalled();
        expect(mocks.runNativeToolCommand).not.toHaveBeenCalled();

        await expect(optimizePdfForSaveAs(tempPath, {optimizeLossless: true})).resolves.toMatchObject({isValid: true});
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            expect.objectContaining({command: 'lossless-rewrite'}),
            expect.objectContaining({commandLabel: 'qpdf(save-as-optimize)'}),
        );
    });

    it('writes Save As optimization to outputPath without mutating the live source file', async () => {
        const sourcePath = join(tempRoot, 'live-source.pdf');
        const outputPath = join(tempRoot, 'staged-output.pdf');
        const optimizedPath = `${outputPath}.optimized`;
        writeFileSync(sourcePath, 'live-original-pdf-bytes');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'smaller');
        });
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(sourcePath, {optimizeLossless: true}, {outputPath})).resolves.toMatchObject({isValid: true});

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            {command: 'lossless-rewrite', inputPath: sourcePath, outputPath: optimizedPath},
            expect.objectContaining({commandLabel: 'qpdf(save-as-optimize)'}),
        );
        expect(mocks.atomicReplace).toHaveBeenCalledWith(optimizedPath, outputPath);
        expect(readFileSyncUtf8(sourcePath)).toBe('live-original-pdf-bytes');
        expect(readFileSyncUtf8(outputPath)).toBe('smaller');
    });

    it('optimizes generated PDFs without semantic preflight', async () => {
        const tempPath = join(tempRoot, 'generated.pdf');
        const optimizedPath = `${tempPath}.optimized`;
        writeFileSync(tempPath, 'generated-pdf-with-padding');
        mocks.runNativeToolCommand.mockImplementation(async () => {
            await writeFile(optimizedPath, 'linearized-pdf');
        });
        const {optimizeGeneratedPdfForInteraction} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizeGeneratedPdfForInteraction(tempPath)).resolves.toMatchObject({isValid: true});

        expect(mocks.analyzePdfConformanceFile).not.toHaveBeenCalled();
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/native/qpdf',
            expect.objectContaining({command: 'lossless-rewrite'}),
            expect.objectContaining({commandLabel: 'qpdf(generated-pdf-optimize)'}),
        );
        expect(readFileSyncUtf8(tempPath)).toBe('linearized-pdf');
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
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(tempPath, {optimizeLossless: true})).resolves.toBeNull();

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
        const {optimizePdfForSaveAs} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(optimizePdfForSaveAs(sourcePath, {optimizeLossless: true}, {outputPath})).resolves.toMatchObject({isValid: true});
        expect((await stat(outputPath)).mode & 0o777).toBe(0o600);
    });

    it('rewrites Optimize candidates with the compacting qpdf arguments and leaves ordinary Save As lossless', async () => {
        const sourcePath = join(tempRoot, 'image-pass.pdf');
        const outputPath = join(tempRoot, 'compacted.pdf');
        writeFileSync(sourcePath, 'appended-image-revision');
        mocks.runNativeToolCommand.mockImplementation(async (_tool: string, command: TQpdfCommand) => {
            if (!('outputPath' in command)) {
                throw new Error(`Unexpected command: ${command.command}`);
            }
            await writeFile(command.outputPath, 'compacted');
        });
        const {optimizePdfForSaveAs, rewritePdfForOptimize} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await rewritePdfForOptimize(sourcePath, outputPath, {compressStreams: true, linearize: true});
        expect(mocks.runNativeToolCommand).toHaveBeenLastCalledWith(
            '/native/qpdf',
            {
                command: 'optimize-rewrite',
                inputPath: sourcePath,
                outputPath,
                optimize: {compressStreams: true, linearize: true},
            },
            expect.objectContaining({commandLabel: 'qpdf(pdf-optimize-final)'}),
        );
        expect(readFileSyncUtf8(outputPath)).toBe('compacted');

        await optimizePdfForSaveAs(sourcePath, {optimizeLossless: true});
        expect(mocks.runNativeToolCommand.mock.lastCall?.[1]).toEqual({
            command: 'lossless-rewrite',
            inputPath: sourcePath,
            outputPath: `${sourcePath}.optimized`,
        });
    });

    it('fails an Optimize rewrite that qpdf refuses instead of keeping the uncompacted revision', async () => {
        const sourcePath = join(tempRoot, 'damaged.pdf');
        writeFileSync(sourcePath, 'damaged');
        mocks.runNativeToolCommand.mockRejectedValue(new Error('qpdf exited with code 2'));
        const {rewritePdfForOptimize} = await import('@electron/features/documents/main/pdfSaveAsOptimization');

        await expect(
            rewritePdfForOptimize(sourcePath, join(tempRoot, 'out.pdf'), {compressStreams: true, linearize: false}),
        ).rejects.toThrow('qpdf exited with code 2');
    });
});

function readFileSyncUtf8(path: string) {
    return readFileSync(path, 'utf8');
}
