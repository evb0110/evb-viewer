import { fstatSync, fsyncSync, readFileSync } from 'node:fs';
import { mkdtemp, readFile, rename, rm, stat, writeFile } from 'node:fs/promises';
import { availableParallelism, tmpdir } from 'node:os';
import { join } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import { PDFDict, PDFDocument, PDFName, PDFRawStream } from 'pdf-lib';
import { expect, it, onTestFinished, vi } from 'vitest';
import { combineImageFilesIntoStoreFile, PDF_IMAGE_COMBINE_HOST_WASM_PATH } from '@app/platform/browser-api/browserPdfImageCombineHost';
import { tryCombineImageInputsWithWasm } from '@app/platform/browser-api/tryCombineImageInputsWithWasm';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';
import { createPdfImageCombineHostWasmRunner, runPdfImageCombineHostInWorker } from '@node-runtime/pdfImageCombineHostWasmRunner';
import { loadStagedWasmFixture } from '../stagedWasmFixture';
import { installBrowserWasmHostShim, SyncBlob } from './browserWasmHostShim';

vi.mock('node:fs', { spy: true });
vi.mock('node:os', { spy: true });

function jpeg(width: number, height: number, color: string) {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = color;
    context.fillRect(0, 0, width, height);
    return canvas.toBuffer('image/jpeg');
}

async function expectPdf(bytes: Uint8Array, inputs: readonly Uint8Array[]) {
    const pdf = await PDFDocument.load(bytes, { updateMetadata: false });
    const pages = pdf.getPages();
    expect(pages.map((page) => page.getMediaBox())).toEqual([
        { x: 0, y: 0, width: 18, height: 10 },
        { x: 0, y: 0, width: 12, height: 24 },
    ]);
    for (const [index, page] of pages.entries()) {
        const resources = page.node.Resources()!.lookup(PDFName.of('XObject'), PDFDict);
        const entries = resources.entries();
        expect(entries).toHaveLength(1);
        const stream = pdf.context.lookup(entries[0]![1]);
        if (!(stream instanceof PDFRawStream)) {
            throw new Error(`Page ${index + 1} does not contain a raw image stream`);
        }
        expect(stream.dict.get(PDFName.of('Filter'))).toEqual(PDFName.of('DCTDecode'));
        expect(Buffer.from(stream.getContents()).equals(inputs[index]!)).toBe(true);
    }
}

function failNextFlush(stage: string) {
    const error = Object.assign(new Error('injected staged flush failure'), { code: 'EIO' });
    let staged: { fd: number; bytes: Buffer } | undefined;
    vi.mocked(fsyncSync).mockImplementationOnce((fd) => {
        staged = { fd, bytes: readFileSync(stage) };
        throw error;
    });
    return {
        error,
        writtenBytes() {
            if (!staged) {
                throw new Error('Expected the post-write flush to run');
            }
            const { fd, bytes } = staged;
            expect(() => fstatSync(fd)).toThrow(expect.objectContaining({ code: 'EBADF' }));
            return bytes;
        },
    };
}

it('keeps the previous PDF after a post-write flush fails and combines complete JPEG pages on a new stage', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-image-combine-host.wasm');
    const root = await mkdtemp(join(tmpdir(), 'evb-combine-host-parity-'));
    const desktop = createPdfImageCombineHostWasmRunner(module);
    const browser = installBrowserWasmHostShim(() => root, [PDF_IMAGE_COMBINE_HOST_WASM_PATH]);
    onTestFinished(async () => {
        vi.restoreAllMocks();
        desktop.dispose();
        browser.dispose();
        await rm(root, { recursive: true, force: true });
    });
    const inputs = [jpeg(18, 10, 'red'), jpeg(12, 24, 'blue')];
    const browserInputs = inputs.map((bytes, index) => ({ fileName: `page-${index}.jpg`, blob: new SyncBlob(bytes) }));
    const inputPaths = browserInputs.map(({ fileName }) => join(root, fileName));
    await Promise.all(inputPaths.map((path, index) => writeFile(path, inputs[index]!)));

    const desktopPath = join(root, 'desktop.pdf');
    expect(desktop.combineImagesToFile({ inputPaths, outputPath: desktopPath }).pageCount).toBe(2);
    const desktopClean = await readFile(desktopPath);
    await expectPdf(desktopClean, inputs);

    const browserPath = join(root, 'browser.pdf');
    expect(await combineImageFilesIntoStoreFile(browserInputs, 'browser-clean.pdf')).toMatchObject({ status: 'written', pageCount: 2 });
    await rename(join(root, 'browser-clean.pdf'), browserPath);
    const browserClean = await readFile(browserPath);
    await expectPdf(browserClean, inputs);
    // This fixture's host-I/O writer emits deterministic PDF metadata on both paths.
    expect(browserClean.equals(desktopClean)).toBe(true);

    const desktopStage = join(root, 'desktop-failed.pdf');
    const desktopFault = failNextFlush(desktopStage);
    expect(() => desktop.combineImagesToFile({ inputPaths, outputPath: desktopPath, stagedOutputPath: desktopStage })).toThrow(
        expect.objectContaining({ code: 'io', message: desktopFault.error.message }),
    );
    expect(desktopFault.writtenBytes().equals(desktopClean)).toBe(true);
    expect((await readFile(desktopPath)).equals(desktopClean)).toBe(true);
    await expect(stat(desktopStage)).rejects.toMatchObject({ code: 'ENOENT' });

    const browserStage = 'browser-failed.pdf';
    const browserFault = failNextFlush(join(root, browserStage));
    await expect(combineImageFilesIntoStoreFile(browserInputs, browserStage)).rejects.toBe(browserFault.error);
    expect(browserFault.writtenBytes().equals(browserClean)).toBe(true);
    expect(browser.openHandles.size).toBe(0);
    expect((await stat(join(root, browserStage))).size).toBe(0);
    await rm(join(root, browserStage));
    expect((await readFile(browserPath)).equals(browserClean)).toBe(true);

    expect(
        desktop.combineImagesToFile({ inputPaths, outputPath: desktopPath, stagedOutputPath: join(root, 'desktop-retry.pdf') }).pageCount,
    ).toBe(2);
    expect((await readFile(desktopPath)).equals(desktopClean)).toBe(true);
    expect(await combineImageFilesIntoStoreFile(browserInputs, 'browser-retry.pdf')).toMatchObject({ status: 'written', pageCount: 2 });
    expect((await readFile(join(root, 'browser-retry.pdf'))).equals(browserClean)).toBe(true);
});

it('matches image page widths identically across desktop single, desktop parallel session-begin, browser file-backed, and browser V7 in-memory', async () => {
    const { module, path: wasmPath } = loadStagedWasmFixture('public/wasm/evb-pdf-image-combine-host.wasm');
    const root = await mkdtemp(join(tmpdir(), 'evb-combine-host-matched-width-'));
    const desktop = createPdfImageCombineHostWasmRunner(module);
    const browser = installBrowserWasmHostShim(() => root, [PDF_IMAGE_COMBINE_HOST_WASM_PATH]);
    onTestFinished(async () => {
        vi.restoreAllMocks();
        desktop.dispose();
        browser.dispose();
        await rm(root, { recursive: true, force: true });
    });

    // 6 inputs so parallel worker path (>4 specs, maxWorkers: 2) exercises pdf-session-begin with imagePageWidthPoints.
    const dimensions = [
        [18, 10],
        [12, 24],
        [30, 15],
        [16, 16],
        [20, 10],
        [10, 20],
    ] as const;
    const inputs = dimensions.map(([w, h], index) => jpeg(w, h, index % 2 === 0 ? 'red' : 'blue'));
    const browserFileInputs = inputs.map((bytes, index) => ({ fileName: `page-${index}.jpg`, blob: new SyncBlob(bytes) }));
    const inputPaths = browserFileInputs.map(({ fileName }) => join(root, fileName));
    await Promise.all(inputPaths.map((path, index) => writeFile(path, inputs[index]!)));

    const W = PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS;
    const desktopSinglePath = join(root, 'desktop-single.pdf');
    expect(desktop.combineImagesToFile({ inputPaths, outputPath: desktopSinglePath, imagePageWidthPoints: W }).pageCount).toBe(6);
    const desktopSingleBytes = await readFile(desktopSinglePath);

    vi.mocked(availableParallelism).mockReturnValue(3);
    const desktopParallelPath = join(root, 'desktop-parallel.pdf');
    const parallelResult = await runPdfImageCombineHostInWorker({
        wasmPath,
        inputPaths,
        outputPath: desktopParallelPath,
        imagePageWidthPoints: W,
        maxWorkers: 2,
    });
    expect(parallelResult.pageCount).toBe(6);
    expect(parallelResult.workerCount).toBeGreaterThanOrEqual(2);
    const desktopParallelBytes = await readFile(desktopParallelPath);

    expect(await combineImageFilesIntoStoreFile(browserFileInputs, 'browser-file.pdf', { imagePageWidthPoints: W })).toMatchObject({
        status: 'written',
        pageCount: 6,
    });
    const browserFileBytes = await readFile(join(root, 'browser-file.pdf'));

    const inMemoryOutcome = await tryCombineImageInputsWithWasm(
        inputs.map((data, index) => ({ fileName: `page-${index}.jpg`, data })),
        { imagePageWidthPoints: W },
    );
    expect(inMemoryOutcome.status).toBe('success');
    const browserMemoryBytes = Buffer.from((inMemoryOutcome as { status: 'success'; data: Uint8Array }).data);

    // Desktop single, desktop parallel session-begin, and browser file-backed emit byte-identical PDFs.
    expect(desktopParallelBytes.equals(desktopSingleBytes)).toBe(true);
    expect(browserFileBytes.equals(desktopSingleBytes)).toBe(true);

    for (const pdfBytes of [desktopSingleBytes, browserMemoryBytes]) {
        const pdf = await PDFDocument.load(pdfBytes, { updateMetadata: false });
        const pages = pdf.getPages();
        expect(pages).toHaveLength(6);
        for (const [index, page] of pages.entries()) {
            const [w, h] = dimensions[index]!;
            const box = page.getMediaBox();
            expect(box.width).toBeCloseTo(W, 3);
            expect(box.height).toBeCloseTo((W * h) / w, 2);
            const resources = page.node.Resources()!.lookup(PDFName.of('XObject'), PDFDict);
            const stream = pdf.context.lookup(resources.entries()[0]![1]);
            expect(stream).toBeInstanceOf(PDFRawStream);
            expect(Buffer.from((stream as PDFRawStream).getContents()).equals(inputs[index]!)).toBe(true);
        }
    }
});
