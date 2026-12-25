import { spawnSync } from 'node:child_process';
import { access, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    PDFDocument,
    PDFName,
    PDFString,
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

/** Three pages with a bookmark inside another one, page labels of two kinds and page 2 as the opening page. */
async function createBook(path: string) {
    const document = await PDFDocument.create();
    const [first, second, third] = [document.addPage(), document.addPage(), document.addPage()].map((page) => page.ref);
    const { context } = document;
    const [outlines, preface, thanks, text] = [context.nextRef(), context.nextRef(), context.nextRef(), context.nextRef()];
    context.assign(outlines, context.obj({ Type: 'Outlines', First: preface, Last: text, Count: 3 }));
    context.assign(
        preface,
        context.obj({
            Title: PDFString.of('Preface'),
            Parent: outlines,
            Next: text,
            First: thanks,
            Last: thanks,
            Count: 1,
            Dest: [first!, 'Fit'],
        }),
    );
    context.assign(thanks, context.obj({ Title: PDFString.of('Thanks'), Parent: preface, Dest: [second!, 'Fit'] }));
    context.assign(text, context.obj({ Title: PDFString.of('Text'), Parent: outlines, Prev: preface, Dest: [third!, 'Fit'] }));
    document.catalog.set(PDFName.of('Outlines'), outlines);
    document.catalog.set(PDFName.of('PageLabels'), context.obj({ Nums: [0, { S: 'r' }, 2, { S: 'D' }] }));
    document.catalog.set(PDFName.of('OpenAction'), context.obj([second!, 'Fit']));
    await writeFile(path, await document.save());
}

async function readCatalog(path: string) {
    return (await runEngine({ kind: 'pdf-operation', options: { operation: 'readCatalog' } }, [path])).report.data;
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

    it('keeps the bookmarks, page labels and opening page that a save does not name', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-native-pdf-save-'));
        const inputPath = join(tempRoot, 'book.pdf');
        await createBook(inputPath);
        const book = await readCatalog(inputPath);
        expect(book).toMatchObject({
            bookmarks: [{ title: 'Preface', items: [{ title: 'Thanks' }] }, { title: 'Text' }],
            openingPageIndex: 1,
        });
        expect(book).toHaveProperty('pageLabels.length', 2);

        async function save(name: string, mutations: object) {
            const outputPath = join(tempRoot, name);
            await runEngine(
                {
                    kind: 'pdf-operation',
                    options: { operation: 'saveMutations', payload: { modifiedAt: 'D:20260829000000Z', mutations } },
                },
                [inputPath],
                { outputPath },
            );
            await verifyPdfStructure(outputPath, 3);
            return readCatalog(outputPath);
        }

        const annotation = {
            author: 'native-integration',
            color: null,
            createdAt: 1,
            markerRect: { height: 0.08, left: 0.2, top: 0.2, width: 0.2 },
            pageIndex: 0,
            stableKey: 'native-integration:note',
            text: 'native integration annotation',
        };
        await expect(save('annotation.pdf', { freeTextNotes: [annotation] })).resolves.toEqual(book);
        const removed = { bookmarks: { totalPages: 3, untitledLabel: 'Untitled', items: [] } };
        await expect(save('removed.pdf', removed)).resolves.toEqual({ ...Object(book), bookmarks: [] });

        const pageLabels = {
            totalPages: 3,
            ranges: [
                { startPage: 1, style: 'r', prefix: '', startNumber: 1 },
                { startPage: 2, style: 'D', prefix: 'A-', startNumber: 1 },
            ],
        };
        const relabelled = await save('labels.pdf', { pageLabels });
        expect(relabelled).toEqual({ ...Object(book), pageLabels: expect.any(Array) });
        expect(relabelled).toMatchObject({ pageLabels: [{ pageIndex: 0 }, { pageIndex: 1, prefix: 'A-' }] });
        await expect(save('opening.pdf', { openingPage: { totalPages: 3, pageIndex: 2 } })).resolves.toEqual({
            ...Object(book),
            openingPageIndex: 2,
        });
        await expect(save('no-opening.pdf', { openingPage: { totalPages: 3, pageIndex: null } })).resolves.toEqual({
            ...Object(book),
            openingPageIndex: null,
        });
    }, NATIVE_INTEGRATION_TIMEOUT_MS);
});
