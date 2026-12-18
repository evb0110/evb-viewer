import { spawnSync } from 'node:child_process';
import { readFileSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { compileWasmBinary, openDocument } from 'evb-pdf-rs';
import { PDFDocument, PDFName, PDFString, StandardFonts, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { PDF_PAGE_LABEL_STYLE_VALUES, type IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import { PDF_VIEWER_DATA_SCHEMA, type TPdfViewerData } from '@contracts/pdfViewerData';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { createPageLabelModel, findPageByPageLabelInput, normalizePageLabelRanges } from '@pdf-core/pdfPageLabels';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');

const CATALOG_SCHEMA = v.object({
    title: v.optional(v.nullable(v.string())),
    pageLabels: v.optional(
        v.array(
            v.object({
                pageIndex: v.number(),
                style: v.optional(v.string()),
                prefix: v.optional(v.string()),
                start: v.optional(v.number()),
            }),
        ),
    ),
});

const PAGE_GEOMETRY_SCHEMA = v.object({
    mediaBox: v.object({ width: v.number(), height: v.number() }),
    cropBox: v.nullable(v.object({ width: v.number(), height: v.number() })),
});

/** A one-page PDF painting `word`; words of one length give files of one length. */
async function pdfWith(word: string, size: [number, number] = [612, 792]): Promise<Uint8Array> {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    document.addPage(size).drawText(word, { font, size: 18, x: 72, y: 700 });
    return document.save({ useObjectStreams: false });
}

function buildSparsePdfBytes(pageCount: number, pageLabelsDict?: string): Uint8Array {
    const objects = [
        `<< /Type /Catalog /Pages 2 0 R${pageLabelsDict ? ` /PageLabels ${pageLabelsDict}` : ''} >>`,
        `<< /Type /Pages /Count ${pageCount} /Kids [3 0 R] >>`,
        '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
    ];
    const parts: string[] = ['%PDF-1.7\n'];
    const offsets: number[] = [0];
    let byteOffset = Buffer.byteLength(parts[0]!, 'utf8');
    for (let i = 0; i < objects.length; i += 1) {
        offsets.push(byteOffset);
        const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
        parts.push(entry);
        byteOffset += Buffer.byteLength(entry, 'utf8');
    }
    const xrefOffset = byteOffset;
    parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
    for (let i = 1; i <= objects.length; i += 1) {
        parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
    }
    parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
    return new Uint8Array(Buffer.from(parts.join(''), 'utf8'));
}

function readExternalPdfInfo(filePath: string): Record<string, string> | null {
    const probe = spawnSync('pdfinfo', ['-v'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return null;
    }
    const result = spawnSync('pdfinfo', [filePath], { encoding: 'utf8' });
    expect(result.status, result.stderr + result.stdout).toBe(0);
    const info: Record<string, string> = {};
    for (const line of result.stdout.split(/\r?\n/u)) {
        const colon = line.indexOf(':');
        if (colon > 0) {
            info[line.slice(0, colon).trim()] = line.slice(colon + 1).trim();
        }
    }
    return info;
}

async function readViewerData(inputPath: string, query: unknown): Promise<TPdfViewerData> {
    const { report } = await runDesktopEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'readViewerData',
                afterPage: 0,
                payload: query,
            },
        },
        [inputPath],
    );
    return v.parse(PDF_VIEWER_DATA_SCHEMA, report.data);
}

describe('desktop evb-engine viewer data, freshness, and page label contracts', () => {
    let root = '';
    let readerModule: WebAssembly.Module;
    let tileModule: WebAssembly.Module;

    beforeAll(async () => {
        [readerModule, tileModule] = await Promise.all([
            compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
            compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        ]);
    });

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-viewer-data-native-'));
    });

    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    async function readText(inputPath: string): Promise<string> {
        const reply = await readViewerData(inputPath, { kind: 'text', pageNumber: 1, options: {} });
        if (reply.kind !== 'text') {
            throw new Error(`Unexpected ${reply.kind} reply`);
        }
        return reply.content.items.map((item) => ('str' in item ? item.str : '')).join('');
    }

    async function readView(inputPath: string): Promise<number[]> {
        const reply = await readViewerData(inputPath, { kind: 'page', pageNumber: 1 });
        if (reply.kind !== 'page') {
            throw new Error(`Unexpected ${reply.kind} reply`);
        }
        return [...reply.view];
    }

    it('never answers stale text or geometry across in-place same-length rewrites, atomic replacement, or engine restarts', async () => {
        const inputPath = join(root, 'document.pdf');
        const alpha = await pdfWith('Alpha');
        const bravo = await pdfWith('Bravo');
        const charlie = await pdfWith('Charl', [500, 700]);
        // Equal lengths ensure length-only caching cannot tell alpha and bravo apart.
        expect(bravo.byteLength).toBe(alpha.byteLength);

        writeFileSync(inputPath, alpha);
        expect(await readText(inputPath)).toBe('Alpha');
        expect(await readView(inputPath)).toEqual([0, 0, 612, 792]);

        // Rewritten in place: same inode and exact byte length, new content.
        const inode = statSync(inputPath).ino;
        writeFileSync(inputPath, bravo);
        expect(statSync(inputPath).ino).toBe(inode);
        expect(await readText(inputPath)).toBe('Bravo');

        // Atomically replaced: new inode at the same path with new geometry and text.
        const staged = join(root, 'staged.pdf');
        writeFileSync(staged, charlie);
        renameSync(staged, inputPath);
        expect(await readView(inputPath)).toEqual([0, 0, 500, 700]);
        expect(await readText(inputPath)).toBe('Charl');

        // Restarting the warm engine serves fresh content after another edit.
        await shutdownDesktopEngine();
        writeFileSync(inputPath, alpha);
        expect(await readText(inputPath)).toBe('Alpha');
        expect(await readView(inputPath)).toEqual([0, 0, 612, 792]);
    });

    it('reads compact labelRanges at 100,000 and 100,001 sparse pages and matches corner-case contracts across desktop engine and D9 viewer WASM', async () => {
        for (const pageCount of [100_000, 100_001]) {
            const lastIndex = pageCount - 1;
            const inputPath = join(root, `sparse-${pageCount}.pdf`);
            writeFileSync(
                inputPath,
                buildSparsePdfBytes(pageCount, `<< /Nums [0 << /S /r >> ${lastIndex} << /S /D /P (Appendix ) /St 1 >>] >>`),
            );
            const docReply = await readViewerData(inputPath, { kind: 'document' });
            expect(docReply).toEqual({ kind: 'document', pageCount, hasLabels: true, hasDestinations: false });

            const rangeReply = await readViewerData(inputPath, { kind: 'labelRanges' });
            expect(rangeReply).toEqual({
                kind: 'labelRanges',
                ranges: [
                    { pageIndex: 0, style: 'r' },
                    { pageIndex: lastIndex, style: 'D', prefix: 'Appendix ', start: 1 },
                ],
            });
            expect(Buffer.byteLength(JSON.stringify(rangeReply), 'utf8')).toBeLessThan(256);
        }

        // Literal "i", "ii", late first range vs dense labels, absent vs empty, max u32 start.
        const literalsPath = join(root, 'literals.pdf');
        writeFileSync(literalsPath, buildSparsePdfBytes(2, '<< /Nums [0 << /P (i) >> 1 << /P (ii) >>] >>'));
        expect(await readViewerData(literalsPath, { kind: 'labelRanges' })).toEqual({
            kind: 'labelRanges',
            ranges: [
                { pageIndex: 0, prefix: 'i' },
                { pageIndex: 1, prefix: 'ii' },
            ],
        });

        const latePath = join(root, 'late.pdf');
        writeFileSync(latePath, buildSparsePdfBytes(4, '<< /Nums [2 << /S /r >>] >>'));
        expect(await readViewerData(latePath, { kind: 'labelRanges' })).toEqual({
            kind: 'labelRanges',
            ranges: [{ pageIndex: 2, style: 'r' }],
        });
        expect(await readViewerData(latePath, { kind: 'labels' })).toEqual({
            kind: 'labels',
            labels: ['', '', 'i', 'ii'],
        });

        const absentPath = join(root, 'absent.pdf');
        writeFileSync(absentPath, buildSparsePdfBytes(2));
        expect(await readViewerData(absentPath, { kind: 'labelRanges' })).toEqual({ kind: 'labelRanges', ranges: null });

        const emptyPath = join(root, 'empty.pdf');
        writeFileSync(emptyPath, buildSparsePdfBytes(2, '<< /Nums [] >>'));
        expect(await readViewerData(emptyPath, { kind: 'labelRanges' })).toEqual({ kind: 'labelRanges', ranges: [] });

        const maxStartPath = join(root, 'max-start.pdf');
        writeFileSync(maxStartPath, buildSparsePdfBytes(2, '<< /Nums [0 << >> 1 << /S /D /P (Max-) /St 4294967295 >>] >>'));
        expect(await readViewerData(maxStartPath, { kind: 'labelRanges' })).toEqual({
            kind: 'labelRanges',
            ranges: [{ pageIndex: 0 }, { pageIndex: 1, style: 'D', prefix: 'Max-', start: 4_294_967_295 }],
        });

        // Parity across desktop readCatalog, desktop readViewerData(labelRanges), and D9 viewer evb-pdf-reader.wasm,
        // including malformed surviving entries, Roman/alphabetic/decimal/Unicode, duplicates, case folding,
        // and truncated huge Roman reverse lookup.
        const parityPdf = ((): Uint8Array => {
            const objects = [
                '<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [-1 << /S /D >> 0 << /P (Cover) >> 1 << /P (Cover) >> 2 << /S /r >> 3 << /S /a /P (Sec-) >> 4 << /S /D /P <FEFF0413043B043004320430002D> /St 4294967295 >> 5 << /S /R /St 4294967295 >> 99 << /S /D >>] >> >>',
                '<< /Type /Pages /Count 6 /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
            ];
            const parts: string[] = ['%PDF-1.7\n'];
            const offsets: number[] = [0];
            let byteOffset = Buffer.byteLength(parts[0]!, 'utf8');
            for (let i = 0; i < objects.length; i += 1) {
                offsets.push(byteOffset);
                const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
                parts.push(entry);
                byteOffset += Buffer.byteLength(entry, 'utf8');
            }
            const xrefOffset = byteOffset;
            parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
            for (let i = 1; i <= objects.length; i += 1) {
                parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
            }
            parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return new Uint8Array(Buffer.from(parts.join(''), 'utf8'));
        })();
        const parityPath = join(root, 'parity.pdf');
        writeFileSync(parityPath, parityPdf);

        const catalogReply = v.parse(
            CATALOG_SCHEMA,
            (await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'readCatalog' } }, [parityPath])).report.data,
        );
        const viewerReply = await readViewerData(parityPath, { kind: 'labelRanges' });
        if (viewerReply.kind !== 'labelRanges') {
            throw new Error(`Unexpected ${viewerReply.kind} reply`);
        }

        const toRanges = (
            items: ReadonlyArray<{
                pageIndex: number;
                style?: string | undefined;
                prefix?: string | undefined;
                start?: number | undefined;
            }>,
        ): IPdfPageLabelRange[] =>
            items.map((item) => ({
                startPage: item.pageIndex + 1,
                style:
                    item.style && (PDF_PAGE_LABEL_STYLE_VALUES as readonly string[]).includes(item.style)
                        ? (item.style as IPdfPageLabelRange['style'])
                        : null,
                prefix: item.prefix ?? '',
                startNumber: item.start ?? 1,
            }));

        const catalogNormalized = normalizePageLabelRanges(toRanges(catalogReply.pageLabels ?? []), 6);
        const viewerNormalized = normalizePageLabelRanges(toRanges(viewerReply.ranges ?? []), 6);
        expect(viewerNormalized).toEqual(catalogNormalized);

        const model = createPageLabelModel(6, viewerNormalized);
        expect(model.labelAt(1)).toBe('Cover');
        expect(model.labelAt(2)).toBe('Cover');
        expect(model.labelAt(3)).toBe('i');
        expect(model.labelAt(4)).toBe('Sec-a');
        expect(model.labelAt(5)).toBe('Глава-4294967295');
        // Duplicate literal resolves to first matching page; case-folded and Unicode lookups work.
        expect(findPageByPageLabelInput('Cover', 6, model)).toBe(1);
        expect(findPageByPageLabelInput('sec-A', 6, model)).toBe(4);
        expect(findPageByPageLabelInput('глава-4294967295', 6, model)).toBe(5);
        // Truncated huge Roman display string resolves safely without hanging.
        expect(findPageByPageLabelInput(`${'M'.repeat(64)}…`, 6, model)).toBe(6);

        // Viewer D9 evb-pdf-reader.wasm enforces the dense Roman expansion ceiling on page 6 (St = 4294967295),
        // while agreeing byte-for-byte on all viewer-safe labels (duplicates, Roman, alphabetic, Unicode).
        const oversizedReaderDoc = await openDocument({
            data: parityPdf.slice(),
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        try {
            await expect(oversizedReaderDoc.getPageLabels()).rejects.toMatchObject({ code: 'too-large' });
        } finally {
            await oversizedReaderDoc.loadingTask.destroy();
        }

        const viewerSafeParityPdf = ((): Uint8Array => {
            const objects = [
                '<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /P (Cover) >> 1 << /P (Cover) >> 2 << /S /r >> 3 << /S /a /P (Sec-) >> 4 << /S /D /P <FEFF0413043B043004320430002D> /St 4294967295 >>] >> >>',
                '<< /Type /Pages /Count 5 /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
            ];
            const parts: string[] = ['%PDF-1.7\n'];
            const offsets: number[] = [0];
            let byteOffset = Buffer.byteLength(parts[0]!, 'utf8');
            for (let i = 0; i < objects.length; i += 1) {
                offsets.push(byteOffset);
                const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
                parts.push(entry);
                byteOffset += Buffer.byteLength(entry, 'utf8');
            }
            const xrefOffset = byteOffset;
            parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
            for (let i = 1; i <= objects.length; i += 1) {
                parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
            }
            parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return new Uint8Array(Buffer.from(parts.join(''), 'utf8'));
        })();
        const readerDoc = await openDocument({
            data: viewerSafeParityPdf,
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        try {
            const readerLabels = await readerDoc.getPageLabels();
            expect(readerLabels).toEqual(['Cover', 'Cover', 'i', 'Sec-a', 'Глава-4294967295']);
        } finally {
            await readerDoc.loadingTask.destroy();
        }
    });

    it('agrees on document title, cropped view geometry, and annotations between desktop evb-engine, D9 viewer WASM, and external pdfinfo', async () => {
        const pdfPath = join(root, 'titled-cropped-annotated.pdf');
        const pdf = await PDFDocument.create();
        pdf.setTitle('Viewer Semantics Contract');
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const page = pdf.addPage([612, 792]);
        page.setCropBox(40, 60, 500, 650);
        page.drawText('Visible cropped body', { font, size: 16, x: 72, y: 650, color: rgb(0.1, 0.1, 0.1) });

        const linkAnnot = pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Link'),
            Rect: [72, 620, 220, 640],
            A: {
                S: PDFName.of('URI'),
                URI: PDFString.of('https://example.org/semantics'),
            },
        });
        const textAnnot = pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Text'),
            Rect: [260, 620, 284, 644],
            Contents: PDFString.of('Margin comment'),
            F: 4,
        });
        page.node.set(PDFName.of('Annots'), pdf.context.obj([pdf.context.register(linkAnnot), pdf.context.register(textAnnot)]));
        const bytes = await pdf.save({ useObjectStreams: false });
        writeFileSync(pdfPath, bytes);

        const externalInfo = readExternalPdfInfo(pdfPath);
        if (externalInfo) {
            expect(externalInfo.Title).toBe('Viewer Semantics Contract');
            expect(Number(externalInfo.Pages)).toBe(1);
        }

        const parsedPdf = await PDFDocument.load(bytes);
        expect(parsedPdf.getTitle()).toBe('Viewer Semantics Contract');

        const desktopGeom = v.parse(
            PAGE_GEOMETRY_SCHEMA,
            (await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } }, [pdfPath])).report
                .data,
        );
        expect(desktopGeom.mediaBox).toEqual({ width: 612, height: 792 });
        expect(desktopGeom.cropBox).toEqual({ width: 500, height: 650 });

        const desktopPage = await readViewerData(pdfPath, { kind: 'page', pageNumber: 1 });
        if (desktopPage.kind !== 'page') {
            throw new Error(`Unexpected ${desktopPage.kind} reply`);
        }
        expect(desktopPage.view).toEqual([40, 60, 540, 710]);
        expect(desktopPage.hasAnnotations).toBe(true);

        const desktopAnnots = await readViewerData(pdfPath, { kind: 'annotations', pageNumber: 1, intent: 'display' });
        if (desktopAnnots.kind !== 'annotations') {
            throw new Error(`Unexpected ${desktopAnnots.kind} reply`);
        }
        expect(desktopAnnots.annotations.map((annot) => annot.subtype).sort()).toEqual(['Link', 'Text']);

        const readerDoc = await openDocument({
            data: bytes.slice(),
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        try {
            const readerMeta = await readerDoc.getMetadata();
            expect(readerMeta.title).toBe('Viewer Semantics Contract');

            const readerPage = await readerDoc.getPage(1);
            expect(readerPage.view).toEqual([40, 60, 540, 710]);
            const readerAnnots = await readerPage.getAnnotations({ intent: 'display' });
            expect(readerAnnots.map((annot) => annot.subtype).sort()).toEqual(['Link', 'Text']);
            expect(readerAnnots).toEqual(
                expect.arrayContaining([
                    expect.objectContaining({ subtype: 'Link', url: 'https://example.org/semantics' }),
                    expect.objectContaining({ subtype: 'Text', contentsObj: expect.objectContaining({ str: 'Margin comment' }) }),
                ]),
            );
        } finally {
            await readerDoc.loadingTask.destroy();
        }
    });
});
