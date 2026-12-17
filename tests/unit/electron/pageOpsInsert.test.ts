import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mkdtemp, readFile, rm, stat, truncate, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import type * as NodeCrypto from 'node:crypto';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';

const randomUuidMock = vi.hoisted(() => vi.fn(() => 'fixed-output-id'));
const runDesktopEngineMock = vi.hoisted(() => vi.fn());
const createPdfFileFromInputPathsMock = vi.hoisted(() => vi.fn());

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
vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => runDesktopEngineMock(...args),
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
            runDesktopEngineMock.mockImplementationOnce(
                async (job: unknown, inputs: readonly string[], options?: { outputPath?: string }) => {
                    expect(job).toEqual({
                        kind: 'pdf-operation',
                        options: {
                            operation: 'insertPages',
                            afterPage: 1,
                        },
                    });
                    expect(inputs).toEqual([workingCopyPath, tempSourcePdfPath]);
                    expect(options?.outputPath).toBe(targetPathOf(workingCopyPath));
                    await writeFile(targetPathOf(workingCopyPath), '%PDF-1.7\ninserted');
                    return { output: targetPathOf(workingCopyPath), report: { pageCount: 3, bytes: 17, appended: false, data: null } };
                },
            );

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
