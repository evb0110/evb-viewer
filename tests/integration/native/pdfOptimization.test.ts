import { execFile } from 'node:child_process';
import { existsSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import {
    PDFDocument,
    PDFName,
    StandardFonts,
} from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import type { IPdfOptimizeProgress } from '@contracts/electronApiDocuments';
import { createRequestId } from '@contracts/shared';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';

const execFileAsync = promisify(execFile);
let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});


const state = vi.hoisted(() => ({ tempRoot: '' }));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => true,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
const TYPESET_PHOTO_FIXTURE = resolve('tests/fixtures/optimize-typeset-photo.pdf');

async function extractText(pdfPath: string) {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const { stdout } = await execFileAsync(pdftotext, [pdfPath, '-']);
    return stdout;
}

/**
 * Page layout:
 * 1: born-digital text (ineligible)
 * 2: searchable scan page 1 (eligible)
 * 3: born-digital text (ineligible)
 * 4: searchable scan page 2 (eligible)
 * 5: typeset page with large photo (ineligible for page replacement, eligible for image recompression)
 */
async function createMixedScanPhotoPdf() {
    const scanDoc = await PDFDocument.load(await readFile(SCAN_FIXTURE));
    const photoDoc = await PDFDocument.load(await readFile(TYPESET_PHOTO_FIXTURE));
    const mixed = await PDFDocument.create();
    const font = await mixed.embedFont(StandardFonts.Helvetica);
    const addTextPage = (label: string) => {
        const page = mixed.addPage([612, 792]);
        page.drawText(label, {
            x: 72,
            y: 700,
            size: 12,
            font,
        });
    };
    addTextPage('MIXED-DIGITAL-PAGE-ONE');
    const [scan1, scan2] = await mixed.copyPages(scanDoc, [0, 1]);
    mixed.addPage(scan1!);
    addTextPage('MIXED-DIGITAL-PAGE-THREE');
    mixed.addPage(scan2!);
    const [photoPage] = await mixed.copyPages(photoDoc, [0]);
    mixed.addPage(photoPage!);
    return mixed.save();
}

let mixedScanPhotoPdf: Uint8Array;

beforeAll(async () => {
    mixedScanPhotoPdf = await createMixedScanPhotoPdf();
});

describe('desktop PDF optimization with source-only page preflight', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-test-'));
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        if (state.tempRoot) {
            await rm(state.tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('preserves text and progress and refuses to save an already compact copy', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'text-only-12.pdf');
        const outputPath = join(state.tempRoot, 'text-only-12-out.pdf');
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber <= 12; pageNumber += 1) {
            const page = pdf.addPage([612, 792]);
            page.drawText(`Born-digital text page ${pageNumber}`, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        }
        await writeFile(inputPath, await pdf.save());
        const originalBytes = await readFile(inputPath);

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'balancedScanned' },
            {
                requestId: createRequestId('opt-text'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('saved');
        expect((await stat(outputPath)).size).toBeLessThan(originalBytes.length);
        expect(await extractText(outputPath)).toBe(await extractText(inputPath));
        const secondPath = join(state.tempRoot, 'text-only-12-repeat.pdf');
        const repeat = await optimizePdfToFile(outputPath, secondPath, { preset: 'balancedScanned' }, {
            requestId: createRequestId('opt-text-repeat'),
        });
        expect(repeat.outcome).toBe('not-smaller');
        expect(repeat.optimizedBytes).toBeGreaterThanOrEqual(repeat.originalBytes!);
        expect(existsSync(secondPath)).toBe(false);
        expect(result.optimizedPages).toBe(0);
        expect(result.pageCount).toBe(12);
        expect(await readFile(inputPath)).toEqual(originalBytes);

        // Progress percents must be monotonically non-decreasing and reach 100%.
        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.some((e) => e.phase === 'rendering' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.some((e) => e.phase === 'assembling' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.at(-1)?.phase).toBe('complete');
        expect(events.at(-1)?.percent).toBe(100);
    });

    it('optimizes sparse eligible scan pages and embedded photos together in one mixed document', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'mixed-sparse.pdf');
        const outputPath = join(state.tempRoot, 'mixed-sparse-out.pdf');
        await writeFile(inputPath, mixedScanPhotoPdf);
        const originalSize = (await stat(inputPath)).size;

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'blackAndWhite' },
            {
                requestId: createRequestId('opt-mixed'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('saved');
        expect(result.pageCount).toBe(5);
        // Both sparse scan pages (2 and 4) replaced + photo page (5) recompressed = 3 optimized pages.
        expect(result.optimizedPages).toBe(3);
        expect(existsSync(outputPath)).toBe(true);
        expect((await stat(outputPath)).size).toBeLessThan(originalSize * 0.5);

        const text = await extractText(outputPath);
        expect(text).toContain('MIXED-DIGITAL-PAGE-ONE');
        expect(text).toContain('Synthetic searchable scan page 1');
        expect(text).toContain('MIXED-DIGITAL-PAGE-THREE');
        expect(text).toContain('Synthetic searchable scan page 2');
        expect(text).toContain('A typeset book with a photograph');

        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.at(-1)?.phase).toBe('complete');
    });

});

describe('desktop PDF optimization through the native engine', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-repeat-'));
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        await rm(state.tempRoot, { recursive: true, force: true });
    });

    /** Each appended revision draws a fresh random trailer `/ID`; mask its hex digits so equal bytes compare equal. */
    function withoutIds(bytes: Uint8Array) {
        return Buffer.from(bytes)
            .toString('latin1')
            .replace(/\/ID\s*\[\s*<[0-9A-Fa-f]*>\s*<[0-9A-Fa-f]*>\s*\]/gu, (match) => match.replace(/[0-9A-Fa-f](?=[0-9A-Fa-f]*>)/gu, '0'));
    }

    async function leftoverScratch() {
        return (await readdir(state.tempRoot)).filter((name) => name.startsWith('engine-'));
    }

    it.each([false, true])('publishes the same Optimize result on repeat runs (linearize %s)', async (linearize) => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, `repeat-${String(linearize)}.pdf`);
        await writeFile(inputPath, mixedScanPhotoPdf);
        const input = await readFile(inputPath);
        const run = (attempt: 'first' | 'repeat') =>
            optimizePdfToFile(
                inputPath,
                join(state.tempRoot, `repeat-${String(linearize)}-${attempt}.pdf`),
                { preset: 'blackAndWhite', settings: { linearize } },
                { requestId: createRequestId(`opt-repeat-${attempt}`) },
            );
        const control = await run('first');
        const repeat = await run('repeat');
        expect(repeat).toEqual({ ...control, path: expect.anything() });
        expect(repeat.outcome).toBe('saved');
        expect(repeat.diagnostics?.linearizeRequested).toBe(linearize);
        const [controlBytes, repeatBytes] = await Promise.all([
            readFile(join(state.tempRoot, `repeat-${String(linearize)}-first.pdf`)),
            readFile(join(state.tempRoot, `repeat-${String(linearize)}-repeat.pdf`)),
        ]);
        expect(withoutIds(repeatBytes)).toEqual(withoutIds(controlBytes));
        expect(await extractText(join(state.tempRoot, `repeat-${String(linearize)}-repeat.pdf`))).toContain(
            'Synthetic searchable scan page 2',
        );
        expect(await readFile(inputPath)).toEqual(input);
        expect(await leftoverScratch()).toEqual([]);
    });

    it.each(['compressingImages', 'optimizing', 'validating'] as const)(
        'leaves the destination and scratch untouched when the input changes or the run is canceled at %s',
        async (phase) => {
            const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
            const inputPath = join(state.tempRoot, `fence-${phase}.pdf`);
            const outputPath = join(state.tempRoot, `fence-${phase}-out.pdf`);
            await writeFile(inputPath, mixedScanPhotoPdf);
            const seconds = 1_700_000_000;
            utimesSync(inputPath, seconds, seconds);
            const input = await readFile(inputPath);
            await writeFile(outputPath, 'existing destination');

            const drift = optimizePdfToFile(
                inputPath,
                outputPath,
                { preset: 'blackAndWhite' },
                {
                    requestId: createRequestId(`opt-drift-${phase}`),
                    onProgress: (progress) => {
                        if (progress.phase === phase && statSync(inputPath).mtimeMs === seconds * 1000) {
                            // Same bytes and the same mtime: only the change time reveals the write.
                            writeFileSync(inputPath, input);
                            utimesSync(inputPath, seconds + 1, seconds + 1);
                            utimesSync(inputPath, seconds, seconds);
                        }
                    },
                },
            );
            await expect(drift).rejects.toThrow('changed on disk');

            const controller = new AbortController();
            const canceled = optimizePdfToFile(
                inputPath,
                outputPath,
                { preset: 'blackAndWhite' },
                {
                    requestId: createRequestId(`opt-cancel-${phase}`),
                    signal: controller.signal,
                    onProgress: (progress) => {
                        if (progress.phase === phase) {
                            controller.abort(new DOMException('Canceled Optimize', 'AbortError'));
                        }
                    },
                },
            );
            await expect(canceled).rejects.toMatchObject({ name: 'AbortError' });
            expect(await readFile(outputPath, 'utf8')).toBe('existing destination');
            expect(await leftoverScratch()).toEqual([]);

            await expect(
                optimizePdfToFile(
                    inputPath,
                    outputPath,
                    { preset: 'blackAndWhite' },
                    { requestId: createRequestId(`opt-healthy-${phase}`) },
                ),
            ).resolves.toMatchObject({ outcome: 'saved' });
            expect(await readFile(inputPath)).toEqual(input);
        },
    );

    it('refuses PDF/A without opt-in and strips PDF/A conformance while preserving other XMP metadata when removePdfa is true', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const { analyzePdfConformanceFile } = await import('@electron/features/documents/main/pdfConformance');
        const { scanPdfMarkerEvidence } = await import('@pdf-core/pdfConformanceHelpers');

        const pdf = await PDFDocument.load(mixedScanPhotoPdf);
        const xmp = new TextEncoder().encode(
            '<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>' +
                '<x:xmpmeta xmlns:x="adobe:ns:meta/">' +
                '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">' +
                '<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">' +
                '<dc:title>Archive Scan</dc:title>' +
                '</rdf:Description>' +
                '<rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">' +
                '<pdfaid:part>3</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance>' +
                '</rdf:Description>' +
                '</rdf:RDF></x:xmpmeta><?xpacket end="w"?>',
        );
        const metadataStream = pdf.context.stream(xmp, {
            Type: 'Metadata',
            Subtype: 'XML',
        });
        pdf.catalog.set(PDFName.of('Metadata'), pdf.context.register(metadataStream));

        const inputPath = join(state.tempRoot, 'pdfa-archive.pdf');
        const outputPath = join(state.tempRoot, 'pdfa-archive-optimized.pdf');
        await writeFile(inputPath, await pdf.save());
        const originalBytes = await readFile(inputPath);

        const before = await analyzePdfConformanceFile(inputPath);
        expect(before.pdfaLevel).toBe('PDF/A-3B');

        await expect(
            optimizePdfToFile(inputPath, outputPath, { preset: 'balancedScanned' }, { requestId: createRequestId('opt-pdfa-refused') }),
        ).rejects.toThrow(/PDF\/A-3B PDF/u);
        expect(existsSync(outputPath)).toBe(false);

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'balancedScanned', removePdfa: true },
            { requestId: createRequestId('opt-pdfa-allowed') },
        );
        expect(result.outcome).toBe('saved');
        expect(result.path).toBe(outputPath);
        expect(existsSync(outputPath)).toBe(true);
        expect(await readFile(inputPath)).toEqual(originalBytes);

        const after = await analyzePdfConformanceFile(outputPath);
        expect(after.pdfaLevel).toBeNull();

        const outputBytes = await readFile(outputPath);
        expect(scanPdfMarkerEvidence(outputBytes).pdfaLevel).toBeNull();
        expect(new TextDecoder('latin1').decode(outputBytes)).toContain('<dc:title>Archive Scan</dc:title>');
    });
});
