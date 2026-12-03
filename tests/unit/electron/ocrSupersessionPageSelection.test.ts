import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {IOcrPdfPageRequest} from '@electron/features/ocr/pipeline/types';

const probe = vi.hoisted(() => {
    const state = {
        invocations: [] as string[][],
        visibilityInvocations: [] as string[][],
        visibilityMaxStdoutBytes: 0,
        invocationOptions: [] as Array<Record<string, unknown> | undefined>,
        textByPage: new Map<number, string>(),
        bboxXmlByPage: new Map<number, string>(),
        visibilityByPage: new Map<number, Record<string, unknown>>(),
        stripIncrementBase64: null as string | null,
        visibilityFailure: null as string | null,
        fail: false,
        failBbox: false,
    };
    const runPdftotext = async (_command: string, args: string[], options?: Record<string, unknown>) => {
        if (args[0] === 'ocr-text-visibility') {
            state.visibilityInvocations.push(args);
            if (args.includes('--close-session')) {
                return {stdout: '', stderr: '', exitCode: 0};
            }
            if (state.visibilityFailure !== null) {
                throw new Error(state.visibilityFailure);
            }
            if (args.includes('--strip-evb-ocr-increment')) {
                if (state.stripIncrementBase64 === null) {
                    throw new Error('strip increment unavailable');
                }
                return {
                    stdout: JSON.stringify({
                        format: 'evb-pdf-ocr-text-visibility',
                        schemaVersion: 4,
                        pages: [],
                        stripIncrementBase64: state.stripIncrementBase64,
                    }),
                    stderr: '',
                    exitCode: 0,
                };
            }
            const {readFile} = await import('node:fs/promises');
            const pagesFile = await readFile(args[args.indexOf('--pages-file') + 1]!, 'utf8');
            const stdout = JSON.stringify({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 4,
                pages: pagesFile
                    .trim()
                    .split('\n')
                    .map(Number)
                    .map((pageNumber) => ({
                        pageNumber,
                        evbOcrLayer: false,
                        paintedText: false,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                        imageCoverage: 0,
                        bitonalImageCoverage: 0,
                        rotation: 0,
                        ...state.visibilityByPage.get(pageNumber),
                    })),
            });
            state.visibilityMaxStdoutBytes = Math.max(state.visibilityMaxStdoutBytes, Buffer.byteLength(stdout));
            const limit = typeof options?.maxStdoutBytes === 'number' ? options.maxStdoutBytes : Infinity;
            if (Buffer.byteLength(stdout) > limit) {
                throw new Error(`stdout exceeded ${limit} bytes`);
            }
            return {
                stdout,
                stderr: '',
                exitCode: 0,
            };
        }
        state.invocations.push(args);
        state.invocationOptions.push(options);
        if (state.fail || (state.failBbox && args.includes('-bbox'))) {
            return Promise.reject(new Error('pdftotext exploded'));
        }
        const firstPage = Number(args[args.indexOf('-f') + 1]);
        const lastPage = Number(args[args.indexOf('-l') + 1]);
        if (args.includes('-bbox')) {
            const pages: string[] = [];
            for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
                pages.push(state.bboxXmlByPage.get(pageNumber) ?? '<page width="100" height="100"/>');
            }
            return Promise.resolve({
                stdout: `<html><body><doc>${pages.join('')}</doc></body></html>`,
                stderr: '',
                exitCode: 0,
            });
        }
        const pages: string[] = [];
        for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
            pages.push(state.textByPage.get(pageNumber) ?? '');
        }
        return Promise.resolve({
            stdout: `${pages.join('\f')}\f`,
            stderr: '',
            exitCode: 0,
        });
    };
    return {
        state,
        runPdftotext,
    };
});

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({runNativeToolCommand: probe.runPdftotext}));

const {selectOcrPagesForSupersession} = await import('@electron/features/ocr/pipeline/selectOcrPagesForSupersession');
const {validateCreateSearchablePdfPayload} = await import('@electron/features/ocr/contracts');
const {getOcrPageSelectionCount, iterateOcrPageRequestBatches} = await import('@ocr-core/ocrPageSelection');

let tempDir: string | null = null;

async function createSourcePdf(pageCount: number) {
    tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-supersession-'));
    const pdf = await PDFDocument.create();
    for (let page = 1; page <= pageCount; page += 1) {
        pdf.addPage([200, 300]);
    }
    const path = join(tempDir, 'source.pdf');
    await writeFile(path, await pdf.save());
    return path;
}

function pageRequests(pageNumbers: readonly number[]): IOcrPdfPageRequest[] {
    return pageNumbers.map((pageNumber) => ({
        pageNumber,
        languages: ['eng'],
    }));
}

function runSelection(
    sourcePdfPath: string,
    pageNumbers: readonly number[],
    logs: Array<[string, string]>,
    supersessionPolicy: TOcrTextSupersessionPolicy = 'missing-only',
) {
    return selectOcrPagesForSupersession({
        sourcePdfPath,
        pages: pageRequests(pageNumbers),
        supersessionPolicy,
        pdftotextBinary: '/fake/pdftotext',
        pdfPageOpsBinary: '/fake/evb-pdf-page-ops',
        tempDir: tempDir!,
        log: (level, message) => {
            logs.push([level, message]);
        },
        signal: new AbortController().signal,
    });
}

afterEach(async () => {
    probe.state.invocations = [];
    probe.state.visibilityInvocations = [];
    probe.state.visibilityMaxStdoutBytes = 0;
    probe.state.invocationOptions = [];
    probe.state.textByPage = new Map();
    probe.state.bboxXmlByPage = new Map();
    probe.state.visibilityByPage = new Map();
    probe.state.stripIncrementBase64 = null;
    probe.state.visibilityFailure = null;
    probe.state.fail = false;
    probe.state.failBbox = false;
    if (tempDir) {
        await rm(tempDir, {
            recursive: true,
            force: true,
        });
        tempDir = null;
    }
});

describe('OCR supersession page selection', () => {
    it('accepts up to 4 request languages and rejects more than 4 languages across pages', () => {
        expect(
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount: 2,
                    languages: ['heb', 'eng', 'ell', 'rus'],
                },
                'four-languages',
            ).pages,
        ).toMatchObject({languages: ['heb', 'eng', 'ell', 'rus']});

        expect(() =>
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount: 2,
                    languages: ['eng', 'rus', 'ell', 'heb', 'deu'],
                },
                'five-languages',
            ),
        ).toThrow('OCR recognition accepts at most 4 languages per request');

        expect(() =>
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                [
                    {
                        pageNumber: 1,
                        languages: ['eng', 'rus'],
                    },
                    {
                        pageNumber: 2,
                        languages: ['ell', 'heb'],
                    },
                    {
                        pageNumber: 3,
                        languages: ['deu'],
                    },
                ],
                'per-page-languages',
            ),
        ).toThrow('OCR recognition accepts at most 4 languages per request');
    });

    it('keeps million-page selections scalar and expands only bounded worker batches', () => {
        for (const pageCount of [100_001, 1_000_001]) {
            const validated = validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount,
                    languages: ['eng'],
                },
                'request-1',
            );
            expect(validated.pages).toEqual({
                kind: 'all',
                pageCount,
                languages: ['eng'],
            });
            expect(getOcrPageSelectionCount(validated.pages)).toBe(pageCount);

            let batchCount = 0;
            let coveredPages = 0;
            let previousLastPage = 0;
            for (const pageBatch of iterateOcrPageRequestBatches(validated.pages)) {
                expect(pageBatch.length).toBeLessThanOrEqual(5_000);
                expect(pageBatch[0]?.pageNumber).toBe(previousLastPage + 1);
                previousLastPage = pageBatch.at(-1)?.pageNumber ?? previousLastPage;
                coveredPages += pageBatch.length;
                batchCount += 1;
            }

            expect(coveredPages).toBe(pageCount);
            expect(previousLastPage).toBe(pageCount);
            expect(batchCount).toBe(Math.ceil(pageCount / 5_000));

            const earlyIterator = iterateOcrPageRequestBatches(validated.pages);
            const firstBatch = earlyIterator.next();
            expect(firstBatch.done).toBe(false);
            expect(firstBatch.value).toHaveLength(5_000);
            expect(earlyIterator.return?.(undefined).done).toBe(true);

            expect(() =>
                validateCreateSearchablePdfPayload(
                    '/tmp/source.pdf',
                    Array.from({length: 100_001}, () => ({
                        pageNumber: 1,
                        languages: ['eng'],
                    })),
                    'request-2',
                ),
            ).toThrow(/maximum size/u);
        }
    });

    it('probes existing text with one process per contiguous page run', async () => {
        const sourcePdfPath = await createSourcePdf(6);
        probe.state.textByPage = new Map([
            [1, 'chapter one'],
            [2, 'chapter two'],
            [4, 'chapter four'],
            [5, 'chapter five'],
            [6, 'chapter six'],
        ]);

        const contiguous = await runSelection(sourcePdfPath, [1, 2, 3, 4, 5, 6], []);
        expect(probe.state.invocations).toHaveLength(1);
        expect(contiguous.pages.map((page) => page.pageNumber)).toEqual([3]);

        probe.state.invocations = [];
        const sparse = await runSelection(sourcePdfPath, [1, 2, 5, 6], []);
        expect(probe.state.invocations).toHaveLength(2);
        expect(sparse.pages).toEqual([]);
    });

    it('batches contiguous pdftotext supersession probes at 256 pages per range', async () => {
        const sourcePdfPath = await createSourcePdf(1);
        for (let pageNumber = 1; pageNumber <= 1_960; pageNumber += 1) {
            probe.state.textByPage.set(pageNumber, `existing page ${pageNumber}`);
        }

        const selection = await runSelection(
            sourcePdfPath,
            Array.from({length: 2_000}, (_unused, index) => index + 1),
            [],
        );

        expect(probe.state.invocations).toEqual([
            ['-f', '1', '-l', '256', sourcePdfPath, '-'],
            ['-f', '257', '-l', '512', sourcePdfPath, '-'],
            ['-f', '513', '-l', '768', sourcePdfPath, '-'],
            ['-f', '769', '-l', '1024', sourcePdfPath, '-'],
            ['-f', '1025', '-l', '1280', sourcePdfPath, '-'],
            ['-f', '1281', '-l', '1536', sourcePdfPath, '-'],
            ['-f', '1537', '-l', '1792', sourcePdfPath, '-'],
            ['-f', '1793', '-l', '2000', sourcePdfPath, '-'],
        ]);
        expect(probe.state.invocationOptions).toHaveLength(8);
        expect(
            probe.state.invocationOptions.every(
                (options) => options?.maxStdoutBytes === 64 * 1024 * 1024 && options?.rejectOnStdoutTruncation === true,
            ),
        ).toBe(true);
        expect(selection.pages.map((page) => page.pageNumber)).toEqual(Array.from({length: 40}, (_unused, index) => 1_961 + index));
    });

    it('keeps the page to text mapping aligned across a batched probe', async () => {
        const sourcePdfPath = await createSourcePdf(5);
        probe.state.textByPage = new Map([[2, 'only page two carries text']]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3, 4, 5], []);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 3, 4, 5]);
        expect(selection.diagnostics).toEqual([
            {
                code: 'OCR_EXISTING_TEXT_SKIPPED',
                severity: 'info',
                pageNumber: 2,
                message: expect.stringContaining('native-text'),
            },
        ]);
        // A page kept for its own text is information about the run, never a
        // warning the renderer presents as a failed page.
        expect(selection.warnings.filter((warning) => warning.includes('Skipped page'))).toEqual([]);
    });

    it('reports a failed text probe instead of silently treating pages as text bearing', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.fail = true;
        const logs: Array<[string, string]> = [];

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], logs);

        expect(selection.pages).toEqual([]);
        expect(selection.diagnostics).toHaveLength(3);
        expect(selection.diagnostics.every((diagnostic) => diagnostic.severity === 'warning')).toBe(true);
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('pdftotext exploded'))).toBe(true);
        expect(selection.warnings.some((warning) => warning.includes('pdftotext exploded'))).toBe(true);
    });

    it('lets replace-all continue when the text probe fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.fail = true;

        const replaceEvb = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-evb');
        // Without an EVB OCR layer in the page streams there is nothing to replace.
        expect(replaceEvb.pages).toEqual([]);

        const replaceAll = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(replaceAll.pages.map((page) => page.pageNumber)).toEqual([1, 2, 3]);
    });

    it('preserves known native and uncertain text when extraction fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.fail = true;
        probe.state.visibilityByPage = new Map([
            [1, {paintedText: true}],
            [2, {uncertain: 'hidden text in a Form cannot be removed'}],
            [3, {hiddenText: true}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([3]);
        expect(selection.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([1, 2]);
    });

    it('reports degraded text visibility analysis instead of swallowing it', async () => {
        const sourcePdfPath = await createSourcePdf(1);
        probe.state.textByPage = new Map([[1, 'existing text']]);
        probe.state.visibilityByPage = new Map([[1, {hiddenText: true}]]);
        probe.state.visibilityFailure = 'evb-pdf-page-ops exploded';
        const logs: Array<[string, string]> = [];

        const selection = await runSelection(sourcePdfPath, [1], logs);

        // Unread text is the document's own, never a layer OCR may replace.
        expect(selection.pages).toEqual([]);
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('evb-pdf-page-ops exploded'))).toBe(true);
        expect(selection.warnings.some((warning) => warning.includes('could not be inspected'))).toBe(true);
    });

    it('keeps a page whose visible text follows a hidden layer and repairs a hidden-only page', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.textByPage = new Map([
            [1, 'stale hidden note Harbor lantern signal'],
            [2, 'Qu1et rneadow'],
        ]);
        probe.state.visibilityByPage = new Map([
            [
                1,
                {
                    paintedText: true,
                    hiddenText: true,
                },
            ],
            [2, {hiddenText: true}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2], []);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([2]);
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                severity: 'info',
            }),
        ]);
        // A preserved page is information about the run, never a warning on it.
        expect(selection.warnings).toEqual([]);
    });

    it('skips a page the writer cannot replace instead of failing the run after recognition', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.textByPage = new Map([[1, 'hidden words']]);
        probe.state.visibilityByPage = new Map([
            [
                1,
                {
                    hiddenText: true,
                    unsupported: 'hidden text shares a content stream with an inline image',
                },
            ],
            [2, {unsupported: 'text clipping rendering modes cannot be replaced safely'}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2], []);

        expect(selection.pages).toEqual([]);
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                severity: 'warning',
                message: expect.stringContaining('inline image'),
            }),
            expect.objectContaining({
                pageNumber: 2,
                severity: 'warning',
                message: expect.stringContaining('clipping'),
            }),
        ]);
    });

    it('probes painted word boxes only for fresh hybrid pages and skips repeat hybrid pages when EVB strip fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.textByPage = new Map([
            [1, 'Native title page text'],
            [2, '8'],
            [3, '22\nRecognized scan body'],
        ]);
        probe.state.visibilityByPage = new Map([
            [1, {paintedText: true, imageCoverage: 0}],
            [2, {paintedText: true, imageCoverage: 0.64}],
            [
                3,
                {
                    evbOcrLayer: true,
                    paintedText: true,
                    imageCoverage: 0.62,
                },
            ],
        ]);
        probe.state.bboxXmlByPage = new Map([
            [2, '<page width="100" height="200"><word xMin="10" yMin="10" xMax="20" yMax="20">8</word></page>'],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([2]);
        expect(selection.pages[0]?.paintedTextBoxes).toEqual([[0.1, 0.05, 0.2, 0.1]]);
        // Page 3 (repeat hybrid) fails closed with a warning because stripIncrementBase64 was unavailable.
        expect(selection.diagnostics).toContainEqual(
            expect.objectContaining({pageNumber: 3, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning'}),
        );
        expect(probe.state.invocations.filter((args) => args.includes('-bbox'))).toEqual([
            ['-cropbox', '-bbox', '-f', '2', '-l', '2', sourcePdfPath, '-'],
        ]);
        expect(probe.state.visibilityInvocations.some((args) => args.includes('--strip-evb-ocr-increment'))).toBe(true);
    });

    it('skips hybrid pages when the desktop bbox probe fails', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.textByPage = new Map([
            [1, '8'],
            [2, '22\nLegacy EVB body'],
        ]);
        probe.state.visibilityByPage = new Map([
            [1, {paintedText: true, imageCoverage: 0.64}],
            [
                2,
                {
                    evbOcrLayer: true,
                    paintedText: true,
                    hiddenText: true,
                    imageCoverage: 0.64,
                },
            ],
        ]);
        probe.state.failBbox = true;

        const failedSelection = await runSelection(sourcePdfPath, [1, 2], [], 'missing-only');
        expect(failedSelection.pages).toEqual([]);
        expect(failedSelection.diagnostics).toEqual([
            expect.objectContaining({pageNumber: 1, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning'}),
            expect.objectContaining({pageNumber: 2, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning'}),
        ]);
    });

    it('reads whole-book visibility in bounded 256-page WASM session windows under the 4 MiB ceiling', async () => {
        const pageCount = 624;
        const sourcePdfPath = await createSourcePdf(1);
        const allPages = Array.from({length: pageCount}, (_, index) => index + 1);
        for (const pageNumber of allPages) {
            probe.state.textByPage.set(pageNumber, `${pageNumber}`);
            probe.state.visibilityByPage.set(pageNumber, {
                paintedText: true,
                imageCoverage: 0.64,
                bitonalImageCoverage: 0.64,
            });
            probe.state.bboxXmlByPage.set(
                pageNumber,
                `<page width="100" height="200"><word xMin="10" yMin="10" xMax="20" yMax="20">${pageNumber}</word></page>`,
            );
        }

        const selection = await selectOcrPagesForSupersession({
            sourcePdfPath,
            pages: pageRequests(allPages),
            supersessionPolicy: 'replace-all',
            pdftotextBinary: '/usr/bin/pdftotext',
            pdfPageOpsBinary: '/app/public/wasm/evb-pdf-page-ops.wasm',
            tempDir: tempDir!,
            log: () => undefined,
            signal: new AbortController().signal,
        });

        expect(selection.pages).toHaveLength(pageCount);
        expect(selection.warnings).toEqual([]);
        // 624 pages / 256 per batch = 3 inspect calls + 1 --close-session call.
        const inspectCalls = probe.state.visibilityInvocations.filter((args) => args.includes('--pages-file'));
        const closeCalls = probe.state.visibilityInvocations.filter((args) => args.includes('--close-session'));
        expect(inspectCalls).toHaveLength(3);
        expect(closeCalls).toHaveLength(1);
        expect(probe.state.visibilityMaxStdoutBytes).toBeLessThan(4 * 1024 * 1024);
    });
});
