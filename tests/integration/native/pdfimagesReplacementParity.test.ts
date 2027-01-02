import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, PDFName, PDFNumber, PDFRawStream } from 'pdf-lib';
import * as v from 'valibot';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { runEngine } from '@scripts/lib/runEngine';
import { scalePdfSourceDpiForUserUnit } from '@tests/helpers/pdfRasterTestGeometry';
import { resolveExternalPdfOracle } from '../../helpers/externalPdfOracle';

const execFileAsync = promisify(execFile);
const ORACLE_PDFIMAGES = resolveExternalPdfOracle('pdfimages');

const inspectedRasterUseSchema = v.object({
    kind: v.string(),
    widthPx: v.number(),
    heightPx: v.number(),
    bitsPerComponent: v.number(),
    objectNumber: v.number(),
    generationNumber: v.number(),
    actualObjectNumber: v.number(),
    actualGenerationNumber: v.number(),
    xPpi: v.number(),
    yPpi: v.number(),
    filters: v.array(v.string()),
    streamLength: v.optional(v.number()),
    decodePolarity: v.optional(v.picklist(['default', 'inverted'])),
    hasJbig2Globals: v.optional(v.boolean()),
    placement: v.tuple([v.number(), v.number(), v.number(), v.number(), v.number(), v.number()]),
    inSoftMaskGroup: v.optional(v.boolean()),
});

const inspectedPdfSchema = v.object({
    pageCount: v.number(),
    pages: v.array(
        v.object({
            pageNumber: v.number(),
            rasterInventoryComplete: v.boolean(),
            rasterUses: v.array(inspectedRasterUseSchema),
        }),
    ),
});

const extractDecodedOutcomeSchema = v.variant('status', [
    v.object({
        status: v.literal('extracted'),
        layer: v.string(),
        format: v.string(),
        widthPx: v.number(),
        heightPx: v.number(),
        decodePolarity: v.optional(v.picklist(['default', 'inverted'])),
        sampleCompatibility: v.optional(v.string()),
    }),
    v.object({
        status: v.literal('unsupported'),
        reason: v.string(),
    }),
    v.object({
        status: v.literal('failed'),
        reason: v.string(),
    }),
]);

interface IPdfImagesListRow {
    pageNumber: number;
    type: string;
    width: number;
    height: number;
    bitsPerComponent: number;
    objectId: number;
    xPpi: number;
    yPpi: number;
}

function parseExternalPdfImagesListRows(output: string): IPdfImagesListRow[] {
    const lines = output
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter(Boolean);
    return lines.flatMap((line) => {
        const parts = line.split(/\s+/u);
        const inline = parts[10] === '[inline]';
        if (parts.length < (inline ? 13 : 14)) {
            return [];
        }
        const pageNumber = Number.parseInt(parts[0] ?? '', 10);
        const width = Number.parseInt(parts[3] ?? '', 10);
        const height = Number.parseInt(parts[4] ?? '', 10);
        const bitsPerComponent = Number.parseInt(parts[7] ?? '', 10);
        const objectId = inline ? 0 : Number.parseInt(parts[10] ?? '', 10);
        const xPpi = Number.parseInt(parts[inline ? 11 : 12] ?? '', 10);
        const yPpi = Number.parseInt(parts[inline ? 12 : 13] ?? '', 10);
        if (
            !Number.isSafeInteger(pageNumber) ||
            pageNumber < 1 ||
            !Number.isSafeInteger(width) ||
            !Number.isSafeInteger(height) ||
            !Number.isSafeInteger(bitsPerComponent) ||
            !Number.isSafeInteger(objectId) ||
            !Number.isFinite(xPpi) ||
            !Number.isFinite(yPpi)
        ) {
            return [];
        }
        return [
            {
                pageNumber,
                type: parts[2] ?? '',
                width,
                height,
                bitsPerComponent,
                objectId,
                xPpi,
                yPpi,
            },
        ];
    });
}

// Real 16x24 sRGB JP2 fixtures decodable by OpenJPEG / Poppler pdfimages.
const REAL_JP2_16X24_BG1 = Buffer.from(
    'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==',
    'base64',
);
const REAL_JP2_16X24_BG2 = Buffer.from(
    'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAADeanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAAQEBAAB/1wAEEBASEhQSEhQSEhQSEhQ/2QAJQABQ3JlYXRlZCBieSBPcGVuSlBFRyB2ZXJzaW9uIDIuNS4w/5AACgAAAAAAWgAB/5PPtAwJID/H1AYLRtfPtAwCZZ/D6gIAAmSgHQQHgMHzhAAPL2PfoHyAwAy3b4DA+QIAIhwKRqA+EMAsA2+AwHwiADahgMOgHQxmri6A/9k=',
    'base64',
);

// Real 16x24 generic-region JBIG2 checkerboard mask (85 bytes, lossless T.88).
const REAL_JBIG2_16X24_CHECKERBOARD = Buffer.from(
    'AAAAADAAAQAAABMAAAAQAAAAGAAAAAAAAAAAAQAAAAAAASYAAQAAACwAAAAQAAAAGAAAAAAAAAAAAAgD//3/Av7+/jjkBNhubZiAAxD/f/9//3//rA==',
    'base64',
);

// Real two-page shared-symbol JBIG2 fixture produced by `jbig2 -s -p -t 0.97` (64x32 px, crisp H/E glyphs).
const REAL_SHARED_JBIG2_GLOBALS = Buffer.from('AAAAAAABAAAAAC0AAAP//f8C/v7+AAAAAgAAAAI6T7hXbAP/WYSFELdxCgcnnSKUaAzFSTof/6w=', 'base64');
const REAL_SHARED_JBIG2_PAGE1 = Buffer.from(
    'AAAAATAAAQAAABMAAABAAAAAIAAAAAAAAAAAAAAAAAAAAgYiAAEAAAAfAAAAQAAAACAAAAAAAAAAAAAAAAAAAASeVodAyW//rA==',
    'base64',
);

const scratchDirs: string[] = [];

async function createScratchDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-pdfimages-engine-parity-'));
    scratchDirs.push(dir);
    return dir;
}

afterEach(async () => {
    await Promise.all(scratchDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

afterAll(async () => {
});

function sha256Hex(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function addPlainImagePage(doc: PDFDocument, widthPt: number, heightPt: number, pxW: number, pxH: number, userUnit?: number) {
    const { context } = doc;
    const page = doc.addPage([widthPt, heightPt]);
    if (userUnit !== undefined) {
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(userUnit));
    }
    const imgRef = context.register(
        PDFRawStream.of(
            context.obj({
                Type: PDFName.of('XObject'),
                Subtype: PDFName.of('Image'),
                Width: PDFNumber.of(pxW),
                Height: PDFNumber.of(pxH),
                ColorSpace: PDFName.of('DeviceGray'),
                BitsPerComponent: PDFNumber.of(8),
            }),
            Buffer.alloc(pxW * pxH),
        ),
    );
    page.node.set(PDFName.of('Resources'), context.obj({ XObject: context.obj({ Im: imgRef }) }));
    page.node.set(PDFName.of('Contents'), context.register(context.stream(`q ${widthPt} 0 0 ${heightPt} 0 0 cm /Im Do Q\n`)));
}

function buildRawPdfFromObjects(objects: ReadonlyArray<string | Buffer>): Buffer {
    const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
    const offsets: number[] = [0];
    let pos = chunks[0]!.byteLength;
    for (let i = 0; i < objects.length; i += 1) {
        offsets.push(pos);
        const header = Buffer.from(`${String(i + 1)} 0 obj\n`, 'ascii');
        const body = typeof objects[i] === 'string' ? Buffer.from(objects[i] as string, 'ascii') : (objects[i] as Buffer);
        const footer = Buffer.from('\nendobj\n', 'ascii');
        chunks.push(header, body, footer);
        pos += header.byteLength + body.byteLength + footer.byteLength;
    }
    const xrefPos = pos;
    let xref = `xref\n0 ${String(offsets.length)}\n0000000000 65535 f \n`;
    for (let i = 1; i < offsets.length; i += 1) {
        xref += `${String(offsets[i]!).padStart(10, '0')} 00000 n \n`;
    }
    xref += `trailer\n<< /Root 1 0 R /Size ${String(offsets.length)} >>\nstartxref\n${String(xrefPos)}\n%%EOF\n`;
    chunks.push(Buffer.from(xref, 'ascii'));
    return Buffer.concat(chunks);
}

function pdfStreamObj(dictExtra: string, data: string | Buffer): Buffer {
    const body = typeof data === 'string' ? Buffer.from(data, 'ascii') : data;
    return Buffer.concat([
        Buffer.from(`<< ${dictExtra} /Length ${String(body.byteLength)} >>\nstream\n`, 'ascii'),
        body,
        Buffer.from('\nendstream', 'ascii'),
    ]);
}

function packGray8MaskPixels(grayPixels: Uint8Array, width: number, height: number): Buffer {
    const stride = Math.ceil(width / 8);
    const out = Buffer.alloc(stride * height);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const pixel = grayPixels[y * width + x]!;
            expect(pixel === 0 || pixel === 255).toBe(true);
            if (pixel === 255) {
                out[y * stride + Math.floor(x / 8)]! |= 0x80 >> (x % 8);
            }
        }
    }
    return out;
}

async function inspectPdfViaEngine(pdfPath: string, pages?: number[]) {
    const { report } = await runEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'inspectScanCleanupPdfFile',
                ...(pages ? { pages } : {}),
            },
        },
        [pdfPath],
    );
    return v.parse(inspectedPdfSchema, report.data);
}

describe('evb-engine pdfimages oracle parity', () => {
    it('matches pdfimages -list across nested Forms, repeated/unused resources, inline images, annotations, ties-to-even PPI, and non-unit UserUnit', async () => {
        const scratch = await createScratchDir();
        const doc = await PDFDocument.create();
        const { context } = doc;

        // Page 1: non-unit UserUnit (2.5) with 600x900 image painted on 144x216 pt -> raw 300 ppi, physical 120 ppi.
        addPlainImagePage(doc, 144, 216, 600, 900, 2.5);

        // Page 2: nested Form painted twice + unused XObject + inline image + visible annotation appearance + hidden annotation.
        const page2 = doc.addPage([288, 288]);
        const formImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(400),
                    Height: PDFNumber.of(400),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const innerFormRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /InnerIm Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: { XObject: { InnerIm: formImgRef } },
            }),
        );
        const outerFormRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /InnerForm Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Matrix: [2, 0, 0, 2, 0, 0],
                Resources: { XObject: { InnerForm: innerFormRef } },
            }),
        );
        const unusedRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(5000),
                    Height: PDFNumber.of(5000),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(3),
            ),
        );
        const annotImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(100),
                    Height: PDFNumber.of(100),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const visibleApRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /Stamp Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: { XObject: { Stamp: annotImgRef } },
            }),
        );
        const hiddenAnnotImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(2000),
                    Height: PDFNumber.of(2000),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const hiddenApRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /Hidden Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: { XObject: { Hidden: hiddenAnnotImgRef } },
            }),
        );
        page2.node.set(
            PDFName.of('Resources'),
            context.obj({
                XObject: context.obj({
                    Outer: outerFormRef,
                    Unused: unusedRef,
                }),
            }),
        );
        page2.node.set(
            PDFName.of('Contents'),
            context.register(
                context.stream(
                    'q 144 0 0 144 0 0 cm /Outer Do /Outer Do Q\n' +
                        'q 288 0 0 288 0 0 cm BI /W 10 /H 10 /BPC 8 /CS /G ID ' +
                        '0'.repeat(100) +
                        ' EI Q\n',
                ),
            ),
        );
        page2.node.set(
            PDFName.of('Annots'),
            context.obj([
                context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Stamp'),
                    Rect: [0, 0, 72, 72],
                    AP: context.obj({ N: visibleApRef }),
                }),
                context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Stamp'),
                    F: PDFNumber.of(2),
                    Rect: [0, 0, 72, 72],
                    AP: context.obj({ N: hiddenApRef }),
                }),
            ]),
        );

        // Page 3: pure vector page (no images).
        const page3 = doc.addPage([200, 200]);
        page3.node.set(PDFName.of('Contents'), context.register(context.stream('0 0 100 100 re f\n')));

        const pdfPath = join(scratch, 'complex-parity.pdf');
        await writeFile(pdfPath, await doc.save({ useObjectStreams: false }));

        const inspected = await inspectPdfViaEngine(pdfPath);
        const { stdout: oracleStdout } = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
        const oracleRows = parseExternalPdfImagesListRows(oracleStdout);

        const engineRows: IPdfImagesListRow[] = inspected.pages.flatMap((page) =>
            page.rasterUses.map((use) => ({
                pageNumber: page.pageNumber,
                type: use.kind,
                width: use.widthPx,
                height: use.heightPx,
                bitsPerComponent: use.bitsPerComponent,
                objectId: use.objectNumber,
                xPpi: use.xPpi,
                yPpi: use.yPpi,
            })),
        );

        expect(inspected.pages.every((page) => page.rasterInventoryComplete)).toBe(true);
        expect(engineRows).toEqual(oracleRows);
        expect(scalePdfSourceDpiForUserUnit(inspected.pages[0]!.rasterUses[0]!.xPpi, 2.5)).toBe(120);
        expect(inspected.pages[2]!.rasterUses).toEqual([]);
    });

    it('matches pdfimages -list across ExtGState transparency group scenarios', async () => {
        const scratch = await createScratchDir();
        const imgObj = pdfStreamObj(
            '/Type /XObject /Subtype /Image /Width 3 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8',
            Buffer.from([0, 255, 0, 255, 0, 255]),
        );
        const groupObj = pdfStreamObj(
            '/Type /XObject /Subtype /Form /BBox [0 0 96 80] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /XObject << /Im 7 0 R >> >>',
            'q 96 0 0 80 0 0 cm /Im Do Q',
        );

        const scenarios = [
            { id: 'group', cmd: 'q /S gs 1 0 0 rg 0 0 96 80 re f Q', expectedCount: 1, expectedXPpi: 2, expectedYPpi: 2 },
            { id: 'group-empty', cmd: 'q /S gs Q', expectedCount: 1, expectedXPpi: 2, expectedYPpi: 2 },
            {
                id: 'group-twice',
                cmd: 'q /S gs 0 0 10 10 re f 20 0 10 10 re f Q',
                expectedCount: 1,
                expectedXPpi: 2,
                expectedYPpi: 2,
            },
            { id: 'group-repeat', cmd: 'q /S gs /S gs Q', expectedCount: 2, expectedXPpi: 2, expectedYPpi: 2 },
            { id: 'group-scaled', cmd: 'q 2 0 0 2 0 0 cm /S gs Q', expectedCount: 1, expectedXPpi: 1, expectedYPpi: 0 },
        ] as const;

        for (const scenario of scenarios) {
            const pdfBytes = buildRawPdfFromObjects([
                '<< /Type /Catalog /Pages 2 0 R >>',
                '<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 96 80] >>',
                '<< /Type /Page /Parent 2 0 R /Resources << /ExtGState << /S 5 0 R >> >> /Contents 4 0 R >>',
                pdfStreamObj('', scenario.cmd),
                '<< /Type /ExtGState /SMask << /S /Luminosity /G 6 0 R >> >>',
                groupObj,
                imgObj,
            ]);
            const pdfPath = join(scratch, `${scenario.id}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const inspected = await inspectPdfViaEngine(pdfPath, [1]);
            expect(inspected.pages[0]?.rasterInventoryComplete, scenario.id).toBe(true);
            const uses = inspected.pages[0]!.rasterUses;
            expect(uses, scenario.id).toHaveLength(scenario.expectedCount);
            for (const use of uses) {
                expect(use.actualObjectNumber, scenario.id).toBe(7);
                expect(use.widthPx, scenario.id).toBe(3);
                expect(use.heightPx, scenario.id).toBe(2);
                expect(use.xPpi, scenario.id).toBe(scenario.expectedXPpi);
                expect(use.yPpi, scenario.id).toBe(scenario.expectedYPpi);
                expect(use.inSoftMaskGroup, scenario.id).toBe(true);
            }

            const { stdout } = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
            const oracleRows = parseExternalPdfImagesListRows(stdout);
            expect(oracleRows, `${scenario.id} vs pdfimages -list`).toHaveLength(scenario.expectedCount);
            for (const row of oracleRows) {
                expect(row.objectId, `${scenario.id} object ID`).toBe(7);
                expect(row.xPpi, `${scenario.id} x-ppi`).toBe(scenario.expectedXPpi);
                expect(row.yPpi, `${scenario.id} y-ppi`).toBe(scenario.expectedYPpi);
            }
        }
    });

    it('extracts decoded three-plane MRC via evb-engine matching pdfimages -png on default & inverted /Decode and rejects shared JBIG2Globals', async () => {
        const scratch = await createScratchDir();
        const imgHeader = '/Type /XObject /Subtype /Image /Width 16 /Height 24';
        const expectedDefaultPacked = Buffer.from(Array.from({ length: 24 }, (_, y) => (y % 2 === 0 ? [0x55, 0xaa] : [0xaa, 0x55])).flat());
        const expectedInvertedPacked = Buffer.from(expectedDefaultPacked.map((b) => ~b & 0xff));

        for (const variant of [
            { name: 'std', decode: '[0 1]', expectedPacked: expectedDefaultPacked },
            { name: 'inv', decode: '[1 0]', expectedPacked: expectedInvertedPacked },
        ]) {
            const pdfBytes = buildRawPdfFromObjects([
                '<< /Type /Catalog /Pages 2 0 R >>',
                '<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 16 24] >>',
                '<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Bg 5 0 R /Fg 6 0 R >> >> /Contents 4 0 R >>',
                pdfStreamObj('', 'q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q'),
                pdfStreamObj(`${imgHeader} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode`, REAL_JP2_16X24_BG1),
                pdfStreamObj(`${imgHeader} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /SMask 7 0 R`, REAL_JP2_16X24_BG2),
                pdfStreamObj(
                    `${imgHeader} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode /Decode ${variant.decode}`,
                    REAL_JBIG2_16X24_CHECKERBOARD,
                ),
            ]);
            const pdfPath = join(scratch, `i3-${variant.name}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const bgOut = join(scratch, `i3-${variant.name}-bg.png`);
            const fgOut = join(scratch, `i3-${variant.name}-fg.jp2`);
            const maskOut = join(scratch, `i3-${variant.name}-mask.png`);

            const [bgRes, fgRes, maskRes] = await Promise.all([
                runEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'extractMrcDecodedFile',
                            payload: { pageNumber: 1, layer: 'background', backgroundFormat: 'png' },
                        },
                    },
                    [pdfPath],
                    { outputPath: bgOut },
                ),
                runEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'extractMrcDecodedFile',
                            payload: { pageNumber: 1, layer: 'foreground' },
                        },
                    },
                    [pdfPath],
                    { outputPath: fgOut },
                ),
                runEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'extractMrcDecodedFile',
                            payload: { pageNumber: 1, layer: 'selectionMask' },
                        },
                    },
                    [pdfPath],
                    { outputPath: maskOut },
                ),
            ]);

            expect(v.parse(extractDecodedOutcomeSchema, bgRes.report.data)).toMatchObject({
                status: 'extracted',
                sampleCompatibility: 'exact',
            });
            expect(v.parse(extractDecodedOutcomeSchema, fgRes.report.data)).toMatchObject({ status: 'extracted' });
            expect(v.parse(extractDecodedOutcomeSchema, maskRes.report.data)).toMatchObject({ status: 'extracted' });

            expect(sha256Hex(await readFile(fgOut))).toBe(sha256Hex(REAL_JP2_16X24_BG2));

            const maskPng = decodePng(await readFile(maskOut));
            expect(maskPng).toMatchObject({ width: 16, height: 24, channels: 1, depth: 8 });
            const repackedMask = packGray8MaskPixels(maskPng.data as Uint8Array, 16, 24);
            expect(repackedMask.equals(variant.expectedPacked)).toBe(true);

            const bgPng = decodePng(await readFile(bgOut));
            expect(bgPng).toMatchObject({ width: 16, height: 24, channels: 3, depth: 8 });

            const popPrefix = join(scratch, `pop-i3-${variant.name}`);
            await execFileAsync(ORACLE_PDFIMAGES, ['-png', pdfPath, popPrefix]);
            const popMaskPng = decodePng(await readFile(`${popPrefix}-002.png`));
            expect(Buffer.from(popMaskPng.data as Uint8Array).equals(repackedMask)).toBe(true);
            const popBgPng = decodePng(await readFile(`${popPrefix}-000.png`));
            expect(Buffer.from(bgPng.data as Uint8Array).equals(Buffer.from(popBgPng.data as Uint8Array))).toBe(true);
        }

        // Shared JBIG2Globals must return unsupported without creating an output file.
        const globalsPdfBytes = buildRawPdfFromObjects([
            '<< /Type /Catalog /Pages 2 0 R >>',
            '<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 64 32] >>',
            '<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Bg 5 0 R /Fg 6 0 R >> >> /Contents 4 0 R >>',
            pdfStreamObj('', 'q 64 0 0 32 0 0 cm /Bg Do /Fg Do Q'),
            pdfStreamObj(
                '/Type /XObject /Subtype /Image /Width 64 /Height 32 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode',
                REAL_JP2_16X24_BG1,
            ),
            pdfStreamObj(
                '/Type /XObject /Subtype /Image /Width 64 /Height 32 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /SMask 7 0 R',
                REAL_JP2_16X24_BG2,
            ),
            pdfStreamObj(
                '/Type /XObject /Subtype /Image /Width 64 /Height 32 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode /DecodeParms << /JBIG2Globals 8 0 R >>',
                REAL_SHARED_JBIG2_PAGE1,
            ),
            pdfStreamObj('', REAL_SHARED_JBIG2_GLOBALS),
        ]);
        const globalsPdfPath = join(scratch, 'shared-jbig2-globals.pdf');
        await writeFile(globalsPdfPath, globalsPdfBytes);
        const globalsMaskOut = join(scratch, 'globals-mask.png');
        const globalsRes = await runEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'extractMrcDecodedFile',
                    payload: { pageNumber: 1, layer: 'selectionMask' },
                },
            },
            [globalsPdfPath],
            { outputPath: globalsMaskOut },
        );
        expect(v.parse(extractDecodedOutcomeSchema, globalsRes.report.data)).toMatchObject({
            status: 'unsupported',
            reason: 'jbig2-globals',
        });
        expect(existsSync(globalsMaskOut)).toBe(false);
    });

    it('matches physical DPI and export pixel dimensions vs external pdfimages oracle across non-unit UserUnit fixtures', async () => {
        const scratch = await createScratchDir();
        const cases = [
            { userUnit: 1, widthPt: 288, heightPt: 432, imgW: 1200, imgH: 1800, expectedRawDpi: 300, expectedPhysicalDpi: 300 },
            { userUnit: 2, widthPt: 144, heightPt: 216, imgW: 1200, imgH: 1800, expectedRawDpi: 600, expectedPhysicalDpi: 300 },
            { userUnit: 2.5, widthPt: 144, heightPt: 216, imgW: 600, imgH: 900, expectedRawDpi: 300, expectedPhysicalDpi: 120 },
            { userUnit: 3, widthPt: 96, heightPt: 144, imgW: 600, imgH: 900, expectedRawDpi: 450, expectedPhysicalDpi: 150 },
        ] as const;

        const doc = await PDFDocument.create();
        for (const item of cases) {
            addPlainImagePage(doc, item.widthPt, item.heightPt, item.imgW, item.imgH, item.userUnit === 1 ? undefined : item.userUnit);
        }
        const pdfPath = join(scratch, 'user-unit-parity.pdf');
        await writeFile(pdfPath, await doc.save({ useObjectStreams: false }));

        const inspected = await inspectPdfViaEngine(pdfPath);
        const { stdout: oracleStdout } = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
        const oracleRows = parseExternalPdfImagesListRows(oracleStdout);

        for (const [idx, item] of cases.entries()) {
            const use = inspected.pages[idx]!.rasterUses[0]!;
            const oracleRow = oracleRows[idx]!;
            expect(use.xPpi).toBe(oracleRow.xPpi);
            expect(use.yPpi).toBe(oracleRow.yPpi);
            expect(use.xPpi).toBe(item.expectedRawDpi);
            const physicalDpi = scalePdfSourceDpiForUserUnit(use.xPpi, item.userUnit);
            expect(physicalDpi).toBe(item.expectedPhysicalDpi);
            expect(Math.round(((item.widthPt * item.userUnit) / 72) * physicalDpi)).toBe(item.imgW);
            expect(Math.round(((item.heightPt * item.userUnit) / 72) * physicalDpi)).toBe(item.imgH);
        }
    });
});
