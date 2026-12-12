import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mkdtemp, readFile, rm, stat, truncate, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import type * as NodeCrypto from 'node:crypto';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';

const randomUuidMock = vi.hoisted(() => vi.fn(() => 'fixed-output-id'));
const runDesktopPageOpsWasmMock = vi.hoisted(() => vi.fn());
const createPdfFileFromInputPathsMock = vi.hoisted(() => vi.fn());

/** The engine's insert command, which reads the document and writes the next revision. */
function expectInsertCommand(args: TDesktopPageOpsRequest<'insertPages'>, workingCopyPath: string, sourcePdfPath: string) {
    expect(args).toEqual({
        kind: 'insertPages',
        inputPath: workingCopyPath,
        outputPath: targetPathOf(workingCopyPath),
        sourcePaths: [sourcePdfPath],
        afterPage: 1,
    });
}

function targetPathOf(workingCopyPath: string) {
    return join(dirname(workingCopyPath), 'next.pdf');
}

vi.mock('node:crypto', async (importOriginal) => {
    const actual = await importOriginal<typeof NodeCrypto>();
    return {
        ...actual,
        randomUUID: () => randomUuidMock(),
    };
});
vi.mock('@electron/features/page-ops/main/resolveNativePageOpsPath', () => ({ resolveNativePageOpsPath: () => '/mock/pdf-page-ops' }));
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: (...args: unknown[]) => runDesktopPageOpsWasmMock(...args),
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));
vi.mock('@electron/image/pdfConversion', () => ({
    createPdfFileFromInputPaths: (...args: unknown[]) => createPdfFileFromInputPathsMock(...args),
    isPdfOrImagePath: (path: string) => /\.(?:pdf|png|jpe?g|webp)$/i.test(path),
}));

describe('page-ops insert service', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        randomUuidMock.mockReturnValue('fixed-output-id');
        createPdfFileFromInputPathsMock.mockResolvedValue(undefined);
    });

    it('keeps an input just above 16 MiB path-backed without reading a merged PDF', async () => {
        const workDir = await mkdtemp(join(tmpdir(), 'page-ops-insert-'));
        const workingCopyPath = join(workDir, 'work.pdf');
        const sourcePath = join(workDir, 'source.png');
        const tempSourcePdfPath = join(workDir, 'insert-source-fixed-output-id.pdf');

        try {
            await writeFile(workingCopyPath, '%PDF-1.7\noriginal');
            await writeFile(sourcePath, new Uint8Array());
            await truncate(sourcePath, 16 * 1024 * 1024 + 1);
            createPdfFileFromInputPathsMock.mockImplementationOnce(async (_sourcePaths: TOpenPath[], outputPath: string) => {
                await writeFile(outputPath, '%PDF-1.7\nnative-merged');
            });
            runDesktopPageOpsWasmMock.mockImplementationOnce(async (_binary, args: TDesktopPageOpsRequest<'insertPages'>) => {
                expectInsertCommand(args, workingCopyPath, tempSourcePdfPath);
                await writeFile(targetPathOf(workingCopyPath), '%PDF-1.7\ninserted');
                return { written: true };
            });

            const { insertPagesFromSourcePaths } = await import('@electron/features/page-ops/main/insertPagesFromSourcePaths.service');

            await insertPagesFromSourcePaths(workingCopyPath, targetPathOf(workingCopyPath), 2, [sourcePath as TOpenPath], 1);

            expect(createPdfFileFromInputPathsMock).toHaveBeenCalledWith([sourcePath], tempSourcePdfPath, {});
            await expect(readFile(targetPathOf(workingCopyPath), 'utf8')).resolves.toBe('%PDF-1.7\ninserted');
            await expect(readFile(workingCopyPath, 'utf8')).resolves.toBe('%PDF-1.7\noriginal');
            await expect(stat(tempSourcePdfPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(workDir, {
                recursive: true,
                force: true,
            });
        }
    });
});
