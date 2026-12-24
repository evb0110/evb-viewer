import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createCanvas, GlobalFonts } from '@napi-rs/canvas';
import { PDFArray, PDFDocument, PDFName, StandardFonts } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { DEFAULT_OCR_RECOGNITION_OPTIONS } from '@contracts/electronApiOcr';
import { buildEngineOcrOptions } from '@contracts/ocrJob';
import { requirePageNumber } from '@contracts/pageNumbers';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { assertOcrPdfSemanticOutput } from '@tests/e2e/electron/helpers/electronApiHelpers';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { readHybridScannedFolioWordCounts, writeHybridScannedFolioFixturePdf } from '@tests/helpers/ocrOutputFixtures';
import { addUnsupportedText } from '@tests/helpers/pdfWithUnsupportedText';

const SCANNED_TEXT = 'Harbor lantern signal';
const SCANNED_FONT = '60px EvbOcrJourneySans';
const TESSDATA_DIR = join('resources', 'tesseract', 'tessdata');
let root = '';
let scanPath = '';

function checkWithExternalQpdf(filePath: string) {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

async function sha256File(filePath: string) {
    return createHash('sha256')
        .update(await readFile(filePath))
        .digest('hex');
}

async function writeScannedTextFixturePdf(filePath: string, text: string, font: string) {
    const canvas = createCanvas(1200, 500);
    const context = canvas.getContext('2d');
    context.font = font;
    canvas.width = Math.max(canvas.width, Math.ceil(context.measureText(text).width) + 120);
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = '#111111';
    context.font = font;
    context.fillText(text, 60, 270);

    const doc = await PDFDocument.create();
    const page = doc.addPage([canvas.width / 2, canvas.height / 2]);
    const image = await doc.embedPng(canvas.toBuffer('image/png'));
    page.drawImage(image, {
        x: 0,
        y: 0,
        width: canvas.width / 2,
        height: canvas.height / 2,
    });
    await writeFile(filePath, await doc.save());
    return filePath;
}

async function runOcrEnginePdf(
    input: string,
    pageNumbers: readonly number[],
    sessionId: string,
    options: {
        supersessionPolicy?: 'missing-only' | 'replace-evb' | 'replace-all';
        replaceAllAcknowledged?: boolean;
        scratch?: string;
    } = {},
) {
    const supersessionPolicy = options.supersessionPolicy ?? 'replace-all';
    const replaceAllAcknowledged = options.replaceAllAcknowledged ?? (supersessionPolicy === 'replace-all' ? true : undefined);
    const pages = pageNumbers.map((pageNumber) => ({
        pageNumber: requirePageNumber(pageNumber),
        languages: ['eng'],
    }));
    const models = ['eng'] as const;
    const outputPath = join(root, `${sessionId}.pdf`);
    const engineOptions = buildEngineOcrOptions(
        pages,
        {
            ...DEFAULT_OCR_RECOGNITION_OPTIONS,
            supersessionPolicy,
            ...(replaceAllAcknowledged === undefined ? {} : { replaceAllAcknowledged }),
        },
        models,
    );
    const result = await runDesktopEngine<'ocr'>(
        { kind: 'ocr', options: engineOptions },
        [input, ...models.map((code) => join(TESSDATA_DIR, `${code}.traineddata`))],
        {
            outputPath,
            ...(options.scratch === undefined ? {} : { scratch: options.scratch }),
        },
    );
    if (result.output !== null) {
        checkWithExternalQpdf(result.output);
    }
    return result;
}

beforeAll(async () => {
    expect(GlobalFonts.registerFromPath('scripts/fixtures/ocr-language-fonts/NotoSans-Regular.ttf', 'EvbOcrJourneySans')).toBeTruthy();
    root = await mkdtemp(join(tmpdir(), 'evb-ocr-output-'));
});

afterAll(async () => {
    await shutdownDesktopEngine();
    if (root) {
        await rm(root, { recursive: true, force: true });
        root = '';
    }
    scanPath = '';
});

describe('scanned text OCR assembly', () => {
    let output = '';

    beforeAll(async () => {
        scanPath = await writeScannedTextFixturePdf(join(root, `ocr-output-${process.pid}.pdf`), SCANNED_TEXT, SCANNED_FONT);
        const result = await runOcrEnginePdf(scanPath, [1], 'scan');
        expect(result.report.outcome).toBe('written');
        expect(result.report.recognizedPages).toBe(1);
        expect(result.report.errors).toEqual([]);
        expect(result.output).not.toBeNull();
        output = result.output!;
        if (result.report.resultSha256 !== undefined) {
            expect(result.report.resultSha256).toBe(await sha256File(output));
        }
    });

    it('assembles the full scanned phrase as searchable text', async () => {
        expect(await assertOcrPdfSemanticOutput(output, SCANNED_TEXT)).toContain('lantern');
    });

    it('recognizes a scan below a printable FreeText note without adding a second copy of the note', async () => {
        const fixture = (name: string) => join('tests', 'fixtures', 'ocr-note-scan', `${name}.pdf`);
        const input = fixture('scanned-with-note');
        const textOf = (path: string) => execFileSync(resolveExternalPdfOracle('pdftotext'), ['-raw', path, '-'], { encoding: 'utf8' });
        const render = (path: string) => execFileSync(resolveExternalPdfOracle('pdftoppm'), ['-r', '72', '-singlefile', path]);
        const check = async (output: string) => {
            const text = textOf(output);
            expect(text).toContain('Quartz county atlas');
            expect(text).toContain('Shelf two');
            expect(text.split('Reviewed note')).toHaveLength(2);
            const doc = await PDFDocument.load(await readFile(output));
            expect(doc.getPage(0).node.Annots()?.size()).toBe(1);
            expect(render(output).equals(render(input))).toBe(true);
        };
        expect(textOf(input).trim()).toBe('Reviewed note');
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            const result = await runOcrEnginePdf(input, [1], `note-${policy}`, { supersessionPolicy: policy });
            expect(result.report.outcome, policy).toBe('written');
            expect(result.output).not.toBeNull();
            await check(result.output!);
            const repeated = await runOcrEnginePdf(result.output!, [1], `note-repeat-${policy}`, { supersessionPolicy: policy });
            if (policy === 'missing-only') {
                expect(repeated.report.outcome).toBe('no-pages-to-process');
                expect(repeated.output).toBeNull();
            } else {
                expect(repeated.report.outcome).toBe('written');
                expect(repeated.output).not.toBeNull();
                await check(repeated.output!);
            }
            for (const name of ['note-without-image', 'native-with-note']) {
                const skipped = await runOcrEnginePdf(fixture(name), [1], `${name}-${policy}`, { supersessionPolicy: policy });
                expect(skipped.report.outcome, name).toBe('no-pages-to-process');
                expect(skipped.output).toBeNull();
            }
            if (policy !== 'replace-all') {
                const foreign = await runOcrEnginePdf(fixture('scan-with-foreign-text'), [1], `note-foreign-${policy}`, { supersessionPolicy: policy });
                expect(foreign.report.outcome).toBe('no-pages-to-process');
                expect(foreign.output).toBeNull();
            }
        }
        const ordinary = await runOcrEnginePdf(fixture('plain-scan'), [1], 'note-plain-control', { supersessionPolicy: 'missing-only' });
        expect(ordinary.report.outcome).toBe('written');
        expect(ordinary.output).not.toBeNull();
        expect(textOf(ordinary.output!).trim()).toBe('Quartz county atlas\nShelf two');
    });

    it('replaces undecodable foreign hidden text under missing-only without changing the scan', async () => {
        const scan = await PDFDocument.load(await readFile(scanPath));
        await addUnsupportedText(scan.getPage(0), true);
        const input = join(root, 'unencoded-hidden-text.pdf');
        await writeFile(input, await scan.save());

        const result = await runOcrEnginePdf(input, [1], 'hidden', { supersessionPolicy: 'missing-only' });
        expect(result.report.outcome).toBe('written');
        expect(result.report.recognizedPages).toBe(1);
        expect(result.report.errors).toContain('Scheduled page 1: existing-text probe was unavailable under missing-only policy');
        expect(result.output).not.toBeNull();

        expect(await assertOcrPdfSemanticOutput(result.output!, SCANNED_TEXT)).toBe(SCANNED_TEXT);
        const render = (path: string) => execFileSync(resolveExternalPdfOracle('pdftoppm'), ['-r', '72', '-singlefile', path]);
        expect(render(result.output!).equals(render(input))).toBe(true);
    });

    it('skips a scan wrapped in unsupported /ActualText under missing-only with an unavailable-probe warning while still OCRing an unmarked twin', async () => {
        const lines = ['Morning train to London', 'Platform two at noon', 'Bring your green ticket.'];
        const canvas = createCanvas(960, 360);
        const context = canvas.getContext('2d');
        context.fillStyle = '#ffffff';
        context.fillRect(0, 0, 960, 360);
        context.fillStyle = '#111111';
        context.font = '48px EvbOcrJourneySans';
        context.fillText(lines[0]!, 40, 100);
        context.fillText(lines[1]!, 40, 190);
        context.fillText(lines[2]!, 40, 280);
        const pngBytes = canvas.toBuffer('image/png');

        const buildFixture = async (withActualText: boolean) => {
            const doc = await PDFDocument.create();
            const page = doc.addPage([480, 180]);
            const image = await doc.embedPng(pngBytes);
            page.drawImage(image, { x: 0, y: 0, width: 480, height: 180 });
            if (withActualText) {
                const contentsObj = page.node.Contents();
                const streamRefs = contentsObj instanceof PDFArray ? contentsObj.asArray() : [contentsObj];
                const bdc = doc.context.register(doc.context.stream(`/Span << /ActualText (${lines.join('\\n')}) >> BDC\n`));
                const emc = doc.context.register(doc.context.stream('\nEMC\n'));
                page.node.set(PDFName.of('Contents'), doc.context.obj([bdc, ...streamRefs, emc]));
            }
            return doc.save();
        };

        const markedPath = join(root, 'actual-text-scan.pdf');
        const unmarkedPath = join(root, 'actual-text-unmarked-twin.pdf');
        await writeFile(markedPath, await buildFixture(true));
        await writeFile(unmarkedPath, await buildFixture(false));

        const preflight = await runDesktopEngine<'ocr'>(
            {
                kind: 'ocr',
                options: buildEngineOcrOptions(
                    [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                    { ...DEFAULT_OCR_RECOGNITION_OPTIONS, supersessionPolicy: 'missing-only' },
                    [],
                    { selectOnly: true },
                ),
            },
            [markedPath],
        );
        expect(preflight.output).toBeNull();
        expect(preflight.report.outcome).toBe('failed');
        expect(preflight.report.neededModels).toEqual([]);
        expect(preflight.report.errors).toContain('Skipped page 1: existing-text probe was unavailable under missing-only policy');
        expect(preflight.report.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                code: 'OCR_EXISTING_TEXT_SKIPPED',
                severity: 'warning',
            }),
        ]);

        const skipped = await runOcrEnginePdf(markedPath, [1], 'actual-text-missing-only', {
            supersessionPolicy: 'missing-only',
        });
        expect(skipped.output).toBeNull();
        expect(skipped.report.outcome).toBe('failed');
        expect(skipped.report.recognizedPages).toBe(0);
        expect(skipped.report.errors).toContain('Skipped page 1: existing-text probe was unavailable under missing-only policy');
        expect(skipped.report.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                code: 'OCR_EXISTING_TEXT_SKIPPED',
                severity: 'warning',
            }),
        ]);

        const unmarked = await runOcrEnginePdf(unmarkedPath, [1], 'actual-text-unmarked-missing-only', {
            supersessionPolicy: 'missing-only',
        });
        expect(unmarked.report.outcome).toBe('written');
        expect(unmarked.report.recognizedPages).toBe(1);
        expect(unmarked.report.errors).toEqual([]);
        expect(unmarked.output).not.toBeNull();
        expect(await assertOcrPdfSemanticOutput(unmarked.output!, lines.join(' '))).toContain('Morning train to London');
    });

    it('writes every scanned word with its horizontal ink box and uniform line vertical band within two points', async () => {
        const bbox = execFileSync(resolveExternalPdfOracle('pdftotext'), ['-bbox', output, '-'], { encoding: 'utf8' });
        const boxes = Array.from(bbox.matchAll(/<word ([^>]+)>(.*?)<\/word>/gu));
        expect(boxes.map((match) => match[2])).toEqual(SCANNED_TEXT.split(' '));
        const context = createCanvas(1200, 500).getContext('2d');
        context.font = SCANNED_FONT;
        const words = SCANNED_TEXT.split(' ');
        const wordMetrics = words.map((word) => context.measureText(word));
        const expectedLineYMin = Math.min(...wordMetrics.map((metrics) => (270 - metrics.actualBoundingBoxAscent) / 2));
        const expectedLineYMax = 270 / 2;
        let scanX = 60;
        const actualYBounds: Array<[number, number]> = [];
        for (const [index, word] of words.entries()) {
            const metrics = wordMetrics[index]!;
            const expected = [
                (scanX - metrics.actualBoundingBoxLeft) / 2,
                expectedLineYMin,
                (scanX + metrics.actualBoundingBoxRight) / 2,
                expectedLineYMax,
            ];
            const actualValues: number[] = [];
            for (const [coordinate, key] of ['xMin', 'yMin', 'xMax', 'yMax'].entries()) {
                const actual = Number(new RegExp(`${key}="([^"]+)"`, 'u').exec(boxes[index]![1]!)?.[1]);
                actualValues.push(actual);
                expect(Math.abs(actual - expected[coordinate]!), `${word} ${key}`).toBeLessThan(2);
            }
            actualYBounds.push([actualValues[1]!, actualValues[3]!]);
            scanX += context.measureText(`${word} `).width;
        }
        // All words on the same upright line must share one uniform vertical selection band.
        for (const [yMin, yMax] of actualYBounds.slice(1)) {
            expect(Math.abs(yMin - actualYBounds[0]![0]!)).toBeLessThan(0.05);
            expect(Math.abs(yMax - actualYBounds[0]![1]!)).toBeLessThan(0.05);
        }
    });

    it('supports selectOnly preflight, resumes from D7 scratch checkpoints, and refuses unacknowledged replace-all', async () => {
        const preflight = await runDesktopEngine<'ocr'>(
            {
                kind: 'ocr',
                options: buildEngineOcrOptions(
                    [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                    { ...DEFAULT_OCR_RECOGNITION_OPTIONS, supersessionPolicy: 'missing-only' },
                    [],
                    { selectOnly: true },
                ),
            },
            [scanPath],
        );
        expect(preflight.output).toBeNull();
        expect(preflight.report.outcome).toBe('selected');
        expect(preflight.report.requestedPages).toBe(1);
        expect(preflight.report.recognizedPages).toBe(0);
        expect(preflight.report.neededModels).toEqual(['eng']);

        await expect(
            runOcrEnginePdf(scanPath, [1], 'unacknowledged-replace-all', {
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: false,
            }),
        ).rejects.toMatchObject({ code: 'invalid-request' });

        const sharedScratch = join(root, 'resume-scratch');
        await mkdir(sharedScratch, { recursive: true });
        const first = await runOcrEnginePdf(scanPath, [1], 'resume-first', { scratch: sharedScratch });
        expect(first.report.outcome).toBe('written');
        expect(first.output).not.toBeNull();

        const checkpointRelPaths = (await readdir(sharedScratch, { recursive: true })).filter((entry) =>
            entry.endsWith('page-1.json'),
        );
        expect(checkpointRelPaths).toHaveLength(1);
        const checkpointPath = join(sharedScratch, checkpointRelPaths[0]!);
        const firstCheckpointMtime = (await stat(checkpointPath)).mtimeMs;

        const resumed = await runOcrEnginePdf(scanPath, [1], 'resume-second', { scratch: sharedScratch });
        expect(resumed.report.outcome).toBe('written');
        expect(resumed.report.recognizedPages).toBe(1);
        expect(resumed.output).not.toBeNull();
        expect((await stat(checkpointPath)).mtimeMs).toBe(firstCheckpointMtime);
        // Each new incremental revision mints a fresh trailer ID, including
        // when the input has no permanent ID. Every other byte must match.
        const withoutNewId = async (path: string) => {
            const pdf = await readFile(path, 'latin1');
            const ids = /\/ID\s*\[\s*<([a-f0-9]{32})>\s*<\1>\s*\]/iu;
            expect(pdf).toMatch(ids);
            return pdf.replace(ids, '/ID');
        };
        expect(await withoutNewId(resumed.output!)).toBe(await withoutNewId(first.output!));
        expect(await assertOcrPdfSemanticOutput(resumed.output!, SCANNED_TEXT)).toBe(SCANNED_TEXT);
    });
});

describe('hybrid OCR assembly', () => {
    let initial = '';
    const pages = [1, 2, 3] as const;

    const assertExpectedCounts = async (pdf: string) => {
        const { counts, pages: extractedPages } = await readHybridScannedFolioWordCounts(pdf);
        expect(counts, JSON.stringify(extractedPages)).toEqual({
            nativePageKeptOnce: 1,
            folioScanBodyRecognized: 1,
            folioNumberNotDuplicated: 1,
            footnoteScanBodyRecognized: 1,
            footnoteNumberNotDuplicated: 1,
            footnoteTextNotDuplicated: 1,
        });
    };

    beforeAll(async () => {
        const input = await writeHybridScannedFolioFixturePdf(join(root, 'hybrid.pdf'));
        const result = await runOcrEnginePdf(input, pages, 'initial');
        expect(result.report.outcome).toBe('written');
        expect(result.report.errors).toEqual([]);
        expect(result.output).not.toBeNull();
        initial = result.output!;
    });

    it('preserves painted folios and footnotes once on the first OCR output', async () => {
        await assertExpectedCounts(initial);
    });

    it('preserves painted folios and footnotes once on the repeated OCR output', async () => {
        const repeated = await runOcrEnginePdf(initial, pages, 'repeated');
        expect(repeated.report.outcome).toBe('written');
        expect(repeated.report.errors).toEqual([]);
        expect(repeated.output).not.toBeNull();
        await assertExpectedCounts(repeated.output!);
    });

    it('writes the same searchable scanned text for one image or hundreds of tiles', async () => {
        for (const n of [1, 256, 768]) {
            const input = join('tests', 'fixtures', 'ocr-tiled-scan', `tiles-${n}.pdf`);
            const result = await runOcrEnginePdf(input, [1], `tiled-${n}`, { supersessionPolicy: 'missing-only' });
            expect(result.report.outcome, `${n} tiles`).toBe('written');
            expect(result.output).not.toBeNull();
            const text = execFileSync(resolveExternalPdfOracle('pdftotext'), ['-raw', result.output!, '-'], { encoding: 'utf8' });
            expect(text.trim()).toBe('Directory archive ledger\nDocument series and volume in the regional archive catalogue');
            const render = (path: string) => execFileSync(resolveExternalPdfOracle('pdftoppm'), ['-r', '72', '-singlefile', path]);
            expect(render(result.output!).equals(render(input))).toBe(true);
        }
    });

    it('skips already searchable hybrid pages under missing-only without rewriting the PDF', async () => {
        const skipped = await runOcrEnginePdf(initial, pages, 'missing-only-skip', {
            supersessionPolicy: 'missing-only',
        });
        expect(skipped.output).toBeNull();
        expect(skipped.report.outcome).toBe('no-pages-to-process');
        expect(skipped.report.recognizedPages).toBe(0);
        expect(skipped.report.diagnostics.map((d) => [d.pageNumber, d.code])).toEqual([
            [1, 'OCR_EXISTING_TEXT_SKIPPED'],
            [2, 'OCR_EXISTING_TEXT_SKIPPED'],
            [3, 'OCR_EXISTING_TEXT_SKIPPED'],
        ]);
    });
});

describe('OCR existing-text preservation policies (R6.1 and R6.2)', () => {
    async function addUnmarkedHiddenLine(pdfPath: string, text: string, position: 'before' | 'after', outPath: string) {
        const doc = await PDFDocument.load(await readFile(pdfPath));
        const page = doc.getPage(0);
        const font = await doc.embedFont(StandardFonts.Helvetica);
        const fontKey = page.node.newFontDictionary(font.name, font.ref);
        const escaped = text.replaceAll('\\', '\\\\').replaceAll('(', '\\(').replaceAll(')', '\\)');
        const foreignStream = doc.context.register(
            doc.context.stream(`q BT 3 Tr ${String(fontKey)} 12 Tf 1 0 0 1 36 36 Tm (${escaped}) Tj ET Q\n`),
        );
        const contentsObj = page.node.Contents();
        const streamRefs = contentsObj instanceof PDFArray ? contentsObj.asArray() : contentsObj ? [contentsObj] : [];
        const updated = position === 'before' ? [foreignStream, ...streamRefs] : [...streamRefs, foreignStream];
        page.node.set(PDFName.of('Contents'), doc.context.obj(updated));
        await writeFile(outPath, await doc.save());
        return outPath;
    }

    function readRawPdfText(pdfPath: string) {
        return execFileSync(resolveExternalPdfOracle('pdftotext'), ['-raw', pdfPath, '-'], { encoding: 'utf8' });
    }

    it('replace-evb preserves another producer hidden text stream in both stream orders while replace-all strips it', async () => {
        // Start from a scanned PDF that already has an EVB OCR layer (`output` has Harbor lantern signal).
        const baseScan = await writeScannedTextFixturePdf(join(root, 'r61-scan.pdf'), SCANNED_TEXT, SCANNED_FONT);
        const firstOcr = await runOcrEnginePdf(baseScan, [1], 'r61-initial', { supersessionPolicy: 'missing-only' });
        expect(firstOcr.report.outcome).toBe('written');
        expect(firstOcr.output).not.toBeNull();

        const foreignMarker = 'FOREIGN_CORRECTED_LINE';

        // Order 1: EVB OCR stream first, foreign hidden text stream after.
        const oursFirst = await addUnmarkedHiddenLine(firstOcr.output!, foreignMarker, 'after', join(root, 'r61-ours-first.pdf'));
        expect(readRawPdfText(oursFirst)).toContain(foreignMarker);
        const oursFirstAfter = await runOcrEnginePdf(oursFirst, [1], 'r61-ours-first-replace-evb', {
            supersessionPolicy: 'replace-evb',
        });
        expect(oursFirstAfter.report.outcome).toBe('written');
        expect(oursFirstAfter.output).not.toBeNull();
        const oursFirstText = readRawPdfText(oursFirstAfter.output!);
        expect(oursFirstText).toContain('Harbor');
        expect(oursFirstText).toContain(foreignMarker);

        // Order 2: foreign hidden text stream first, EVB OCR stream after.
        const theirsFirst = await addUnmarkedHiddenLine(firstOcr.output!, foreignMarker, 'before', join(root, 'r61-theirs-first.pdf'));
        expect(readRawPdfText(theirsFirst)).toContain(foreignMarker);
        const theirsFirstAfter = await runOcrEnginePdf(theirsFirst, [1], 'r61-theirs-first-replace-evb', {
            supersessionPolicy: 'replace-evb',
        });
        expect(theirsFirstAfter.report.outcome).toBe('written');
        expect(theirsFirstAfter.output).not.toBeNull();
        const theirsFirstText = readRawPdfText(theirsFirstAfter.output!);
        expect(theirsFirstText).toContain('Harbor');
        expect(theirsFirstText).toContain(foreignMarker);

        // Replace All still removes both EVB and foreign hidden text.
        const replaceAllAfter = await runOcrEnginePdf(oursFirst, [1], 'r61-replace-all', {
            supersessionPolicy: 'replace-all',
            replaceAllAcknowledged: true,
        });
        expect(replaceAllAfter.report.outcome).toBe('written');
        expect(replaceAllAfter.output).not.toBeNull();
        const replaceAllText = readRawPdfText(replaceAllAfter.output!);
        expect(replaceAllText).toContain('Harbor');
        expect(replaceAllText).not.toContain(foreignMarker);
    });

    it('missing-only preserves foreign hidden text on a mixed EVB page, does not grow text layers across repeat runs, and still repairs legacy damaged EVB layers', async () => {
        const baseScan = await writeScannedTextFixturePdf(join(root, 'r61-f1-scan.pdf'), SCANNED_TEXT, SCANNED_FONT);
        const firstOcr = await runOcrEnginePdf(baseScan, [1], 'r61-f1-initial', { supersessionPolicy: 'missing-only' });
        expect(firstOcr.report.outcome).toBe('written');
        expect(firstOcr.output).not.toBeNull();

        const foreignMarker = 'FOREIGN_KEPT_ON_MISSING_ONLY';
        const countPageContentStreams = async (pdfPath: string) => {
            const doc = await PDFDocument.load(await readFile(pdfPath));
            const contentsObj = doc.getPage(0).node.Contents();
            return contentsObj instanceof PDFArray ? contentsObj.size() : contentsObj ? 1 : 0;
        };

        for (const order of ['after', 'before'] as const) {
            const mixedPath = await addUnmarkedHiddenLine(firstOcr.output!, foreignMarker, order, join(root, `r61-f1-${order}.pdf`));
            const afterReplaceEvb = await runOcrEnginePdf(mixedPath, [1], `r61-f1-${order}-replace-evb`, {
                supersessionPolicy: 'replace-evb',
            });
            expect(afterReplaceEvb.output).not.toBeNull();
            const streamsAfterReplaceEvb = await countPageContentStreams(afterReplaceEvb.output!);

            // First Fill missing text run on the mixed page must keep foreign hidden text.
            const firstFill = await runOcrEnginePdf(afterReplaceEvb.output!, [1], `r61-f1-${order}-fill-1`, {
                supersessionPolicy: 'missing-only',
            });
            const afterFirstPath = firstFill.output ?? afterReplaceEvb.output!;
            const firstText = readRawPdfText(afterFirstPath);
            expect(firstText, `${order} first missing-only keeps foreign text`).toContain(foreignMarker);
            expect(firstText.match(/Harbor/gu)?.length, `${order} first missing-only keeps one EVB layer`).toBe(1);
            expect(await countPageContentStreams(afterFirstPath), `${order} first missing-only stream count`).toBe(
                streamsAfterReplaceEvb,
            );

            // Second Fill missing text run must not grow text layers or duplicate text.
            const secondFill = await runOcrEnginePdf(afterFirstPath, [1], `r61-f1-${order}-fill-2`, {
                supersessionPolicy: 'missing-only',
            });
            const afterSecondPath = secondFill.output ?? afterFirstPath;
            const secondText = readRawPdfText(afterSecondPath);
            expect(secondText, `${order} second missing-only keeps foreign text`).toContain(foreignMarker);
            expect(secondText.match(/Harbor/gu)?.length, `${order} second missing-only keeps one EVB layer`).toBe(1);
            expect(await countPageContentStreams(afterSecondPath), `${order} second missing-only stream count`).toBe(
                streamsAfterReplaceEvb,
            );
        }

        // Legacy damaged EVB layer (line-wide /ActualText with no foreign hidden text) is still repaired once,
        // and a second missing-only run skips it as current-generation EVB OCR.
        const legacyDoc = await PDFDocument.load(await readFile(baseScan));
        const legacyPage = legacyDoc.getPage(0);
        const font = await legacyDoc.embedFont(StandardFonts.Helvetica);
        const fontKey = legacyPage.node.newFontDictionary(font.name, font.ref);
        const legacyEvbStream = legacyDoc.context.register(
            legacyDoc.context.stream(
                `% EVB_VIEWER_OCR_LAYER_BEGIN\nq BT 3 Tr ${String(fontKey)} 12 Tf /Span << /ActualText (Legacy broken line) >> BDC 1 0 0 1 36 36 Tm (Legacy) Tj EMC ET Q\n% EVB_VIEWER_OCR_LAYER_END\n`,
            ),
        );
        const baseContents = legacyPage.node.Contents();
        const baseRefs = baseContents instanceof PDFArray ? baseContents.asArray() : baseContents ? [baseContents] : [];
        legacyPage.node.set(PDFName.of('Contents'), legacyDoc.context.obj([legacyEvbStream, ...baseRefs]));
        const legacyPath = join(root, 'r61-f1-legacy-evb.pdf');
        await writeFile(legacyPath, await legacyDoc.save());

        const repaired = await runOcrEnginePdf(legacyPath, [1], 'r61-f1-legacy-repair-1', {
            supersessionPolicy: 'missing-only',
        });
        expect(repaired.report.outcome).toBe('written');
        expect(repaired.output).not.toBeNull();
        const repairedText = readRawPdfText(repaired.output!);
        expect(repairedText).toContain('Harbor');
        expect(repairedText).not.toContain('Legacy');

        const secondLegacy = await runOcrEnginePdf(repaired.output!, [1], 'r61-f1-legacy-repair-2', {
            supersessionPolicy: 'missing-only',
        });
        expect(secondLegacy.output).toBeNull();
        expect(secondLegacy.report.outcome).toBe('no-pages-to-process');
    });

    it('missing-only keeps correct foreign and EVB alphanumeric identifiers, digits-only, and ordinary prose', async () => {
        const idScan = await writeScannedTextFixturePdf(join(root, 'r62-id-scan.pdf'), 'B0I15S8', SCANNED_FONT);

        // Correct foreign alphanumeric identifier stays untouched under missing-only.
        const foreignIdPdf = await addUnmarkedHiddenLine(idScan, 'B0I15S8', 'after', join(root, 'r62-foreign-id.pdf'));
        const foreignSkip = await runOcrEnginePdf(foreignIdPdf, [1], 'r62-foreign-id-missing-only', {
            supersessionPolicy: 'missing-only',
        });
        expect(foreignSkip.output).toBeNull();
        expect(foreignSkip.report.outcome).toBe('no-pages-to-process');
        expect(readRawPdfText(foreignIdPdf).trim()).toBe('B0I15S8');

        // Digits-only and ordinary prose foreign hidden text also stay under missing-only.
        for (const [slug, text] of [
            ['digits', '123456'],
            ['prose', 'Archive'],
        ] as const) {
            const pdf = await addUnmarkedHiddenLine(idScan, text, 'after', join(root, `r62-${slug}.pdf`));
            const skipped = await runOcrEnginePdf(pdf, [1], `r62-${slug}-missing-only`, {
                supersessionPolicy: 'missing-only',
            });
            expect(skipped.output, slug).toBeNull();
            expect(skipped.report.outcome, slug).toBe('no-pages-to-process');
        }

        // Running missing-only twice on a single-identifier scan writes once, then skips on the second run.
        const firstEvb = await runOcrEnginePdf(idScan, [1], 'r62-evb-first', { supersessionPolicy: 'missing-only' });
        expect(firstEvb.report.outcome).toBe('written');
        expect(firstEvb.output).not.toBeNull();
        const secondEvb = await runOcrEnginePdf(firstEvb.output!, [1], 'r62-evb-second', {
            supersessionPolicy: 'missing-only',
        });
        expect(secondEvb.output).toBeNull();
        expect(secondEvb.report.outcome).toBe('no-pages-to-process');
    });
});
