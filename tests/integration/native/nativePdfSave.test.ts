import { spawnSync } from 'node:child_process';
import { access, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    PDFDocument,
    StandardFonts,
    rgb,
} from 'pdf-lib';
import { afterEach, describe, expect, it } from 'vitest';
import { runEngine } from '@scripts/lib/runEngine';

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
        runEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [path]),
        runEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [path]),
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

    it('saves a real tiny PDF with evb-engine, validates its structure and writes nothing for a rejected change', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-native-pdf-save-'));
        const inputPath = join(tempRoot, 'input.pdf');
        const nativeOutputPath = join(tempRoot, 'native-output.pdf');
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

        const saved = await runEngine(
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

        await expect(PDFDocument.load(await readFile(nativeOutputPath))).resolves.toMatchObject({ getPageCount: expect.any(Function) });

        await expect(
            runEngine(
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
    }, NATIVE_INTEGRATION_TIMEOUT_MS);
});
