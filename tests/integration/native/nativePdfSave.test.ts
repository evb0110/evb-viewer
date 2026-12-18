import { spawnSync } from 'node:child_process';
import {
    access,
    mkdir,
    mkdtemp,
    readdir,
    readFile,
    rm,
    stat,
    symlink,
    writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    PDFDocument,
    StandardFonts,
    rgb,
} from 'pdf-lib';
import {
    afterAll,
    afterEach,
    describe,
    expect,
    it,
} from 'vitest';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { copyFileAtomic } from '@electron/file-access/documentFileWriteAtomic';

const NATIVE_INTEGRATION_TIMEOUT_MS = 120_000;

async function createTinyPdf(path: string) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    const page = document.addPage([
        612,
        792,
    ]);
    page.drawText('Native PDF integration fixture', {
        color: rgb(0.12, 0.12, 0.12),
        font,
        size: 20,
        x: 72,
        y: 720,
    });
    await writeFile(path, await document.save());
}

async function verifyPdfStructure(path: string, expectedPageCount: number) {
    const [check, pageCount] = await Promise.all([
        runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [path]),
        runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [path]),
    ]);
    expect(check.report).toEqual({ pageCount: expectedPageCount, warnings: [] });
    expect(pageCount.report.pageCount).toBe(expectedPageCount);
    const qpdfProbe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (qpdfProbe.error === undefined && qpdfProbe.status === 0) {
        const qpdfCheck = spawnSync('qpdf', ['--check', path], { encoding: 'utf8' });
        expect(qpdfCheck.status, qpdfCheck.stderr + qpdfCheck.stdout).toBe(0);
    }
}

describe('native PDF save integration', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
            tempRoot = '';
        }
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it('saves a real tiny PDF with evb-engine, validates structure, publishes atomically, and reopens after failure', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-native-pdf-save-'));
        const inputPath = join(tempRoot, 'input.pdf');
        const nativeOutputPath = join(tempRoot, 'native-output.pdf');
        const publishedPath = join(tempRoot, 'published.pdf');
        const failedOutputPath = join(tempRoot, 'failed-output.pdf');
        await createTinyPdf(inputPath);
        const mutations = {
            freeTextNotes: [{
                author: 'native-integration',
                color: null,
                createdAt: 1,
                markerRect: {
                    height: 0.08,
                    left: 0.2,
                    top: 0.2,
                    width: 0.2,
                },
                pageIndex: 0,
                stableKey: 'native-integration:note',
                text: 'native integration annotation',
            }],
        };

        const saved = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutations',
                    payload: {
                        modifiedAt: 'D:20260829000000Z',
                        mutations,
                    },
                },
            },
            [inputPath],
            { outputPath: nativeOutputPath },
        );
        expect(saved.output).toBe(nativeOutputPath);
        expect(saved.report.appended).toBe(true);
        expect((await stat(nativeOutputPath)).size).toBeGreaterThan((await stat(inputPath)).size);
        await verifyPdfStructure(nativeOutputPath, 1);

        await copyFileAtomic(nativeOutputPath, publishedPath);
        await verifyPdfStructure(publishedPath, 1);
        await expect(PDFDocument.load(await readFile(publishedPath))).resolves.toMatchObject({ getPageCount: expect.any(Function) });
        const publishedBeforeFailure = await readFile(publishedPath);

        await expect(
            runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'saveMutations',
                        payload: {
                            modifiedAt: 'D:20260829000000Z',
                            mutations: { unknown: true },
                        },
                    },
                },
                [inputPath],
                { outputPath: failedOutputPath },
            ),
        ).rejects.toMatchObject({ code: expect.any(String) });
        await expect(access(failedOutputPath)).rejects.toMatchObject({ code: 'ENOENT' });

        await expect(copyFileAtomic(failedOutputPath, publishedPath, { durable: true })).rejects.toBeTruthy();
        await verifyPdfStructure(publishedPath, 1);
        await expect(readFile(publishedPath)).resolves.toEqual(publishedBeforeFailure);
        await expect(PDFDocument.load(await readFile(publishedPath))).resolves.toMatchObject({ getPageCount: expect.any(Function) });

        // Exclusive staging guard: copyFileAtomic must refuse an existing temporaryPath without deleting it.
        const existingTempPath = join(tempRoot, 'preexisting.tmp');
        await writeFile(existingTempPath, 'do-not-clobber', 'utf8');
        await expect(copyFileAtomic(nativeOutputPath, publishedPath, { temporaryPath: existingTempPath })).rejects.toMatchObject({
            code: 'EEXIST',
        });
        await expect(readFile(existingTempPath, 'utf8')).resolves.toBe('do-not-clobber');
        await expect(readFile(publishedPath)).resolves.toEqual(publishedBeforeFailure);

        // Competing directory and symlink-to-directory guards on copyNewFile (including racing past initial lstat).
        const { copyNewFile } = await import('@document-store/nodeStorePort');
        const competingDir = join(tempRoot, 'competing-dir');
        await mkdir(competingDir);
        await expect(copyNewFile(nativeOutputPath, competingDir)).rejects.toMatchObject(
            process.platform === 'win32' ? { code: expect.stringMatching(/^(?:EEXIST|EPERM)$/u) } : { code: 'EEXIST' },
        );
        expect(await readdir(competingDir)).toEqual([]);

        if (process.platform !== 'win32') {
            const symlinkTargetDir = join(tempRoot, 'symlink-target-dir');
            const competingSymlink = join(tempRoot, 'competing-symlink');
            await mkdir(symlinkTargetDir);
            await symlink(symlinkTargetDir, competingSymlink);
            await expect(copyNewFile(nativeOutputPath, competingSymlink)).rejects.toMatchObject({ code: 'EEXIST' });
            expect(await readdir(symlinkTargetDir)).toEqual([]);
        }
    }, NATIVE_INTEGRATION_TIMEOUT_MS);
});
