import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { degrees, PDFDocument, PDFName, PDFString, rgb } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TPdfPageTileRequest } from '@contracts/pdfPageImage';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsDecodePageImageStaged,
    executeDesktopPageOpsRequest,
    loadPdfPageOpsWasmModule,
    loadPdfTileWasmModule,
} from '@node-runtime/pdfPageOpsWasmRunner';

function rgbaAt(bytes: Uint8Array, width: number, x: number, y: number) {
    const offset = (y * width + x) * 4;
    return Array.from(bytes.subarray(offset, offset + 4));
}

const inputPath = resolve('tests/fixtures/viewer/compound-paint.pdf');
function request(tile: TPdfPageTileRequest): TDesktopPageOpsRequest<'decodePageImage'> {
    return { kind: 'decodePageImage', inputPath, request: tile };
}

describe('desktop single-page PDF rendering using the shipped WASM pair', () => {
    async function tileReader(width = 300, height = 120, scale = 1) {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        return (inputPath: string, pageNumber: number, intent: TPdfPageTileRequest['intent'], hiddenAnnotationIds: string[] = []) => {
            const { pixels } = executeDesktopPageOpsRequest(
                runner,
                {
                    kind: 'decodePageImage',
                    inputPath,
                    request: {
                        pageNumber,
                        width,
                        height,
                        matrix: [scale, 0, 0, -scale, 0, height],
                        opaque: true,
                        intent,
                        hiddenAnnotationIds,
                    },
                },
                host,
            );
            expect(pixels).toHaveLength(width * height * 4);
            return pixels!;
        };
    }

    async function widgetInkReader() {
        const read = await tileReader();
        return (...args: Parameters<typeof read>) => {
            const pixels = read(...args);
            let ink = 0;
            // Count only the widget interior. Page text and field borders are outside it.
            for (let y = 47; y < 73; y++) {
                for (let x = 17; x < 108; x++) {
                    if (pixels[(y * 300 + x) * 4]! < 128) {
                        ink++;
                    }
                }
            }
            return ink;
        };
    }

    it('falls back to the MediaBox for disjoint crops and preserves a partially overlapping crop', async () => {
        const read = await tileReader();
        const pdf = await PDFDocument.create();
        for (const x of [320, 300, 100]) {
            const page = pdf.addPage([300, 120]);
            page.setCropBox(x, 0, 250, 120);
            page.drawRectangle({ x: 0, y: 0, width: 300, height: 120, color: rgb(0, 1, 0) });
        }
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-crop-'));
        try {
            const path = join(scratch, 'crop.pdf');
            await writeFile(path, await pdf.save());
            for (const intent of ['display', 'print'] as const) {
                for (const page of [1, 2, 3]) {
                    const pixels = read(path, page, intent);
                    expect(rgbaAt(pixels, 300, 150, 60)).toEqual([0, 255, 0, 255]);
                    expect(rgbaAt(pixels, 300, 50, 60)).toEqual(page === 3 ? [255, 255, 255, 255] : [0, 255, 0, 255]);
                }
            }
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('paints the inherited text field on the second page only when the widget is visible', async () => {
        const ink = await widgetInkReader();
        const path = resolve('native/pdf-page-ops/tests/fixtures/ws03/form-bad-co.pdf');
        expect(ink(path, 2, 'none')).toBe(0);
        expect(ink(path, 2, 'print')).toBe(0);
        expect(ink(path, 2, 'display', ['23R'])).toBe(0);
        expect(ink(path, 2, 'display')).toBeGreaterThan(70);
    });

    it('rebuilds a stale normal appearance from the parent value only when the form requests it', async () => {
        const ink = await widgetInkReader();
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([300, 120]);
        const { context } = pdf;
        const font = context.register(context.obj({ Type: 'Font', Subtype: 'Type1', BaseFont: 'Helvetica' }));
        const field = context.obj({ FT: 'Tx', V: PDFString.of('Hello') });
        const parent = context.register(field);
        const normal = context.register(context.flateStream('', { Type: 'XObject', Subtype: 'Form', BBox: [0, 0, 95, 30] }));
        const widget = context.register(
            context.obj({ Type: 'Annot', Subtype: 'Widget', Rect: [15, 45, 110, 75], Parent: parent, F: 4, AP: { N: normal } }),
        );
        field.set(PDFName.of('Kids'), context.obj([widget]));
        page.node.set(PDFName.of('Annots'), context.obj([widget]));
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-widget-'));
        try {
            for (const needAppearances of [false, true]) {
                pdf.catalog.set(
                    PDFName.of('AcroForm'),
                    context.obj({
                        Fields: [parent],
                        DA: PDFString.of('/Custom 12 Tf 0 g'),
                        DR: { Font: { Custom: font } },
                        NeedAppearances: needAppearances,
                    }),
                );
                const path = join(scratch, String(needAppearances) + '.pdf');
                await writeFile(path, await pdf.save({ updateFieldAppearances: false }));
                const painted = ink(path, 1, 'display');
                expect(ink(path, 1, 'print')).toBe(painted);
                expect(ink(path, 1, 'none')).toBe(0);
                expect(painted > 20).toBe(needAppearances);
            }
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('paints a combo display label from its export value or selected index, retaining a valid stored appearance', async () => {
        const read = await tileReader();
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([300, 120]);
        const { context } = pdf;
        const label = PDFString.of('Oak tree');
        const code = PDFString.of('Q');
        const option = context.register(context.obj([code, context.register(label)]));
        const field = context.obj({ FT: 'Ch', Ff: 1 << 17, Opt: [option, PDFString.of('Other')], V: code });
        const parent = context.register(field);
        const widget = context.obj({ Type: 'Annot', Subtype: 'Widget', Parent: parent, F: 4, Rect: [15, 45, 110, 75] });
        const ref = context.register(widget);
        field.set(PDFName.of('Kids'), context.obj([ref]));
        page.node.set(PDFName.of('Annots'), context.obj([ref]));
        const form = context.obj({ Fields: [parent], DA: PDFString.of('/Helv 12 Tf 0 g') });
        pdf.catalog.set(PDFName.of('AcroForm'), form);
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-combo-'));
        try {
            const save = async (name: string) => {
                const path = join(scratch, name + '.pdf');
                await writeFile(path, await pdf.save({ updateFieldAppearances: false }));
                return path;
            };
            const first = await save('export');
            const blank = read(first, 1, 'none');
            const painted = read(first, 1, 'display');
            expect(Buffer.compare(painted, blank)).not.toBe(0);
            expect(Buffer.compare(read(first, 1, 'print'), painted)).toBe(0);
            // Both private export codes and stale /V must give way to the chosen label.
            field.set(PDFName.of('V'), PDFString.of('Other'));
            field.set(PDFName.of('I'), context.obj([context.register(context.obj(0))]));
            const normal = context.register(context.flateStream('', { Type: 'XObject', Subtype: 'Form', BBox: [0, 0, 95, 30] }));
            widget.set(PDFName.of('AP'), context.obj({ N: normal }));
            expect(Buffer.compare(read(await save('stored'), 1, 'display'), blank)).toBe(0);
            form.set(PDFName.of('NeedAppearances'), context.obj(true));
            expect(Buffer.compare(read(await save('regenerated'), 1, 'display'), painted)).toBe(0);
            field.delete(PDFName.of('I'));
            field.delete(PDFName.of('Opt'));
            field.delete(PDFName.of('V'));
            field.set(PDFName.of('DV'), label);
            expect(Buffer.compare(read(await save('literal'), 1, 'display'), painted)).toBe(0);
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('clips a scrolled list to the widget and paints each selected row with its text', async () => {
        const read = await tileReader();
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([300, 120]);
        const { context } = pdf;
        const choices = ['Hidden', 'First', 'Middle', 'Last', 'Outside'].map((text) => PDFString.of(text));
        const parent = context.obj({ FT: 'Ch', Ff: 1 << 21, Opt: choices, V: [choices[1]!, choices[3]!], TI: 1 });
        const field = context.register(parent);
        const ref = context.register(context.obj({ Type: 'Annot', Subtype: 'Widget', Parent: field, Rect: [15, 40, 120, 90] }));
        parent.set(PDFName.of('Kids'), context.obj([ref]));
        page.node.set(PDFName.of('Annots'), context.obj([ref]));
        pdf.catalog.set(PDFName.of('AcroForm'), context.obj({ Fields: [field], DA: PDFString.of('/Helv 12 Tf 0 g') }));
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-list-'));
        try {
            const path = join(scratch, 'list.pdf');
            await writeFile(path, await pdf.save({ updateFieldAppearances: false }));
            const pixels = read(path, 1, 'display');
            const selected = rgbaAt(pixels, 300, 100, 38);
            expect(selected[0]).toBeCloseTo(153, -1);
            expect(selected[1]).toBeCloseTo(193, -1);
            expect(selected[2]).toBeCloseTo(218, -1);
            expect(rgbaAt(pixels, 300, 100, 54)).toEqual([255, 255, 255, 255]);
            expect(rgbaAt(pixels, 300, 100, 70)).toEqual(selected);
            for (const top of [30, 46, 62]) {
                const row = pixels.subarray(top * 300 * 4, (top + 16) * 300 * 4);
                expect(row.some((value, index) => index % 4 === 0 && value < 100)).toBe(true);
            }
            expect(pixels.subarray(80 * 300 * 4).every((value) => value === 255)).toBe(true);
            expect(read(path, 1, 'print').every((value) => value === 255)).toBe(true);
            expect(read(path, 1, 'display', [String(ref.objectNumber) + 'R']).every((value) => value === 255)).toBe(true);
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('uses the PDF DeviceRGB samples when the embedded JP2 declares sYCC', async () => {
        const read = await tileReader(64, 48, 4 / 3);
        const fixtures = resolve('native/pdf-page-ops/tests/fixtures/scan-raster-jpx');
        const actual = read(join(fixtures, 'sycc444.pdf'), 1, 'display');
        const reference = read(join(fixtures, 'rgb-alpha.pdf'), 1, 'display');
        expect(rgbaAt(actual, 64, 0, 0)).toEqual([0, 71, 142, 255]);
        expect(Buffer.compare(actual, reference)).toBe(0);
    });

    it('knocks out the earlier red object only in the isolated knockout group', async () => {
        const read = await tileReader(300, 390, 0.5);
        const pixels = read(inputPath, 3, 'display');
        // Both groups paint blue with Multiply. Only the right one replaces its siblings.
        const blue = rgbaAt(pixels, 300, 230, 205);
        expect(blue[2]).toBeGreaterThan(200);
        expect(rgbaAt(pixels, 300, 70, 205)[2]).toBeLessThan(50);
        expect(rgbaAt(pixels, 300, 205, 205)).toEqual(blue);
    });

    it('keeps only the last translucent fill in a triple overlap when the soft mask is explicitly off', async () => {
        const read = await tileReader();
        const pdf = await PDFDocument.create();
        const { context } = pdf;
        const fills = '1 0 0 rg 0 0 120 120 re f /Half gs 0 1 0 rg 180 0 -120 120 re f 0 0 1 rg 90 0 160 120 re f*';
        for (const { isolated, hidden } of [
            { isolated: true },
            { isolated: false },
            { isolated: undefined },
            { isolated: false, hidden: true },
        ]) {
            const page = pdf.addPage([300, 120]);
            const group = context.register(
                context.flateStream(fills, {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 300, 120],
                    Group: { S: 'Transparency', I: isolated, K: true },
                    Resources: { ExtGState: { Half: { BM: 'Multiply', ca: 0.5, SMask: 'None' } } },
                }),
            );
            const backdrop = isolated ? '' : '0.8 0.4 0.2 rg 0 0 300 120 re f ';
            page.node.set(
                PDFName.of('Resources'),
                context.obj({
                    XObject: { Group: group },
                    ExtGState: hidden ? { Hide: { ca: 0 } } : undefined,
                }),
            );
            const draw = hidden ? '/Hide gs /Group Do' : '/Group Do';
            page.node.set(PDFName.of('Contents'), context.register(context.flateStream(backdrop + draw)));
        }
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-knockout-'));
        try {
            const path = join(scratch, 'overlap.pdf');
            await writeFile(path, await pdf.save());
            const pixels = read(path, 1, 'display');
            const sample = (x: number) => rgbaAt(pixels, 300, x, 60);
            expect(sample(30)).toEqual([255, 0, 0, 255]);
            expect(sample(75)[1]).toBe(255);
            const blue = sample(220);
            expect(blue[2]).toBe(255);
            expect(blue[0]).toBeCloseTo(127.5, -1);
            expect(sample(100)).toEqual(blue);
            expect(sample(150)).toEqual(blue);
            // Non-isolated is the PDF default. Half-opacity blue with Multiply
            // halves red and green and preserves the backdrop's blue channel.
            for (const page of [2, 3]) {
                const painted = read(path, page, 'display');
                const solo = rgbaAt(painted, 300, 220, 60);
                // The two 8-bit blend terms round the blue channel up by one.
                expect(solo).toEqual([102, 51, 52, 255]);
                expect(rgbaAt(painted, 300, 100, 60)).toEqual(solo);
            }
            // The page's zero group opacity must still hide the local /Half fill.
            const hidden = read(path, 4, 'display');
            expect(rgbaAt(hidden, 300, 100, 60)).toEqual(rgbaAt(hidden, 300, 275, 60));
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('matches a separate translated render across both internal tile seams, including a blend boundary', async () => {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        // The top left of the multiply rectangle at (120, 680) crosses both seams.
        const tile: TPdfPageTileRequest = {
            pageNumber: 3,
            width: 2048,
            height: 2048,
            matrix: [4, 0, 0, -4, 1516, 4716],
            intent: 'display',
            opaque: true,
        };
        const { pixels } = executeDesktopPageOpsRequest(runner, request(tile), host);
        expect(pixels?.length).toBe(tile.width * tile.height * 4);
        const size = 64;
        const offset = 1996 - size / 2;
        const translated = request({
            ...tile,
            width: size,
            height: size,
            matrix: [4, 0, 0, -4, tile.matrix[4] - offset, tile.matrix[5] - offset],
        });
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-tiles-'));
        try {
            const path = join(scratch, 'render.rgba');
            const result = executeDesktopPageOpsDecodePageImageStaged(runner, translated, host, path);
            expect(result).toEqual({ written: true, byteLength: size * size * 4 });
            const bytes = await readFile(path);
            expect(bytes.subarray(0, 4).equals(bytes.subarray(-4))).toBe(false);
            for (let row = 0; row < size; row++) {
                const start = ((offset + row) * tile.width + offset) * 4;
                expect(bytes.subarray(row * size * 4, (row + 1) * size * 4).equals(pixels!.subarray(start, start + size * 4))).toBe(true);
            }
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });
    it('renders alpha and white backdrops independently on the same source', async () => {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        const render = (opaque: boolean) =>
            executeDesktopPageOpsRequest(
                runner,
                request({
                    pageNumber: 1,
                    width: 600,
                    height: 780,
                    matrix: [1, 0, 0, -1, 0, 780],
                    intent: 'none',
                    opaque,
                }),
                host,
            ).pixels!;
        const transparent = render(false);
        const white = render(true);
        expect([...transparent.subarray(0, 4)]).toEqual([0, 0, 0, 0]);
        expect([...white.subarray(0, 4)]).toEqual([255, 255, 255, 255]);
        const painted = (120 * 600 + 320) * 4;
        expect(transparent[painted + 3]).toBe(255);
        expect(white.subarray(painted, painted + 4)).toEqual(transparent.subarray(painted, painted + 4));
    });
    it('honors layer usage independently of annotation visibility on the display, print and scan paths', async () => {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        const inputPath = resolve('tests/fixtures/pdf-raster/policy.pdf');
        const white = [255, 255, 255, 255];
        const blue = [0, 0, 255, 255];
        const red = [255, 0, 0, 255];
        const cases = [
            [{ intent: 'none' }, [white, white, white, white]],
            [{ intent: 'none', layerPolicy: 'intent-usage', layerIntent: 'print' }, [blue, white, white, white]],
            [{ intent: 'none', layerPolicy: 'pdf-default' }, [blue, white, white, white]],
            [{ intent: 'display', layerPolicy: 'intent-usage' }, [white, red, red, white]],
            [{ intent: 'display', layerPolicy: 'pdf-default' }, [blue, red, red, white]],
            [{ intent: 'print', layerPolicy: 'intent-usage' }, [blue, white, red, red]],
            [{ intent: 'print', layerPolicy: 'pdf-default' }, [blue, white, red, red]],
        ] as const;
        for (const [options, expected] of cases) {
            const { pixels } = executeDesktopPageOpsRequest(
                runner,
                {
                    kind: 'decodePageImage',
                    inputPath,
                    request: { pageNumber: 1, width: 100, height: 40, matrix: [1, 0, 0, -1, 0, 40], opaque: true, ...options },
                },
                host,
            );
            // One optional-content rectangle and three appearances with different View/Print flags.
            expect(
                [10, 30, 55, 80].map((x) => rgbaAt(pixels!, 100, x, 30)),
                JSON.stringify(options),
            ).toEqual(expected);
        }
    });

    it('recovers the original stamp pixels and soft mask independently of page and appearance rotations', async () => {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([100, 80]);
        page.setRotation(degrees(90));
        const { context } = pdf;
        const attributes = { Type: 'XObject', Subtype: 'Image', Width: 2, Height: 1, BitsPerComponent: 8 };
        const mask = context.register(context.flateStream(Uint8Array.of(255, 128), { ...attributes, ColorSpace: 'DeviceGray' }));
        const image = context.register(
            context.flateStream(Uint8Array.of(255, 0, 0, 0, 255, 0), {
                ...attributes,
                ColorSpace: 'DeviceRGB',
                SMask: mask,
                EVBImageSourceLength: 64,
            }),
        );
        const appearance = context.register(
            context.flateStream('q 0 20 -10 0 10 0 cm /Photo Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 10, 20],
                Resources: { XObject: { Photo: image } },
            }),
        );
        const annotation = context.register(
            context.obj({
                Type: 'Annot',
                Subtype: 'Stamp',
                Rect: [10, 20, 20, 40],
                F: 4,
                EVBPlacedImage: true,
                NM: PDFString.of('placed-image-native:test'),
                AP: { N: appearance },
            }),
        );
        page.node.set(PDFName.of('Annots'), context.obj([annotation]));
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-stamp-'));
        try {
            const inputPath = join(scratch, 'stamp.pdf');
            await writeFile(inputPath, await pdf.save());
            const stamp = { num: image.objectNumber, gen: image.generationNumber };
            const inspect = (num: number) =>
                executeDesktopPageOpsRequest(runner, {
                    kind: 'readViewerData',
                    inputPath,
                    query: { kind: 'stampSize', pageNumber: 1, ref: { num, gen: 0 } },
                });
            expect(inspect(stamp.num)).toEqual({ kind: 'stampSize', width: 2, height: 1 });
            for (const other of [mask, appearance, annotation]) {
                expect(inspect(other.objectNumber)).toEqual({ kind: 'unsupported' });
            }
            const { pixels } = executeDesktopPageOpsRequest(
                runner,
                {
                    kind: 'decodePageImage',
                    inputPath,
                    request: { pageNumber: 1, width: 2, height: 1, matrix: [1, 0, 0, -1, 0, 1], opaque: false, intent: 'none', stamp },
                },
                host,
            );
            expect([...pixels!]).toEqual([255, 0, 0, 255, 0, 255, 0, 128]);
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });

    it('paints live FreeText replacements in their original slots, removes deletions, and appends new notes last', async () => {
        const runner = createPdfPageOpsWasmRunner(await loadPdfPageOpsWasmModule());
        const host = { tileWasmModule: await loadPdfTileWasmModule() };
        async function makePage(rectangles: [number, number, string][]) {
            const pdf = await PDFDocument.create();
            const page = pdf.addPage([100, 40]);
            const { context } = pdf;
            const annotations = rectangles.map(([left, right, color]) => {
                const form = context.register(
                    context.flateStream(color + ' rg 0 0 10 10 re f', {
                        Type: 'XObject',
                        Subtype: 'Form',
                        BBox: [0, 0, 10, 10],
                        Resources: {},
                    }),
                );
                return context.register(
                    context.obj({
                        Type: 'Annot',
                        Subtype: 'FreeText',
                        F: 4,
                        Rect: [left, 0, right, 40],
                        AP: { N: form },
                    }),
                );
            });
            page.node.set(PDFName.of('Annots'), context.obj(annotations));
            return { bytes: await pdf.save(), ids: annotations.map((ref) => String(ref.objectNumber) + 'R') };
        }
        const source = await makePage([
            [0, 40, '1 0 0'],
            [40, 60, '1 0 0'],
            [20, 35, '0 0 1'],
            [60, 100, '0 0 1'],
        ]);
        const writer = await makePage([
            [0, 40, '0 1 0'],
            [80, 100, '1 0 0'],
        ]);
        const scratch = await mkdtemp(join(tmpdir(), 'desktop-pdf-edits-'));
        try {
            const inputPath = join(scratch, 'edited.pdf');
            await writeFile(inputPath, source.bytes);
            const render = (edits?: TPdfPageTileRequest['edits']) => {
                const { pixels } = executeDesktopPageOpsRequest(
                    runner,
                    {
                        kind: 'decodePageImage',
                        inputPath,
                        request: {
                            pageNumber: 1,
                            width: 100,
                            height: 40,
                            matrix: [1, 0, 0, -1, 0, 40],
                            opaque: true,
                            intent: 'display',
                            ...(edits ? { edits } : {}),
                        },
                    },
                    host,
                );
                return [10, 25, 50, 70, 90].map((x) => rgbaAt(pixels!, 100, x, 20));
            };
            const red = [255, 0, 0, 255];
            const blue = [0, 0, 255, 255];
            expect(render()).toEqual([red, blue, red, blue, blue]);
            expect(
                render({
                    documents: [Buffer.from(writer.bytes).toString('base64')],
                    entries: [
                        { action: 'replace', id: source.ids[0]!, appearanceDocument: 0, appearanceIndex: 0 },
                        { action: 'delete', id: source.ids[1]! },
                        { action: 'retain', id: source.ids[2]! },
                        { action: 'append', id: 'new-note', appearanceDocument: 0, appearanceIndex: 1 },
                    ],
                }),
            ).toEqual([[0, 255, 0, 255], blue, [255, 255, 255, 255], blue, red]);
            expect(render()).toEqual([red, blue, red, blue, blue]);
        } finally {
            await rm(scratch, { recursive: true, force: true });
        }
    });
});
