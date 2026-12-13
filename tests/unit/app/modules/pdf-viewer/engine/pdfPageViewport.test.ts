import type { PDFDocumentProxy, PDFPageProxy } from 'pdfjs-dist/legacy/build/pdf.mjs';
import {
    createPdfPageViewport,
    type IPdfPageViewport,
    type IPdfPageViewportCloneOptions,
    type IPdfPageViewportOptions,
    type IPdfPageViewportRawDims,
} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { PDFDocument, PDFName, PDFNumber, degrees } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

type TPdfjsPageViewportInstance = ReturnType<PDFPageProxy['getViewport']>;
type TPdfjsPageViewportConstructor = new (params: {
    viewBox: number[];
    userUnit: number;
    scale: number;
    rotation: number;
    offsetX?: number | undefined;
    offsetY?: number | undefined;
    dontFlip?: boolean | undefined;
}) => TPdfjsPageViewportInstance;

const NUMERIC_EPSILON = 1e-9;

function expectCloseNumber(actual: number, expected: number, label: string) {
    const tolerance = Math.max(NUMERIC_EPSILON, Math.abs(expected) * 1e-12);
    expect(Math.abs(actual - expected), `${label}: actual=${String(actual)} expected=${String(expected)}`).toBeLessThanOrEqual(tolerance);
}

function expectViewportsEquivalent(actual: IPdfPageViewport, reference: TPdfjsPageViewportInstance, label: string) {
    expect(actual.viewBox, `${label} viewBox`).toEqual(reference.viewBox);
    expect(actual.userUnit, `${label} userUnit`).toBe(reference.userUnit);
    expect(actual.scale, `${label} scale`).toBe(reference.scale);
    expect(actual.rotation, `${label} rotation`).toBe(reference.rotation);
    expect(actual.offsetX, `${label} offsetX`).toBe(reference.offsetX);
    expect(actual.offsetY, `${label} offsetY`).toBe(reference.offsetY);
    expectCloseNumber(actual.width, reference.width, `${label} width`);
    expectCloseNumber(actual.height, reference.height, `${label} height`);
    expect(actual.rawDims, `${label} rawDims`).toEqual(reference.rawDims);
    expect(actual.transform).toHaveLength(6);
    for (let i = 0; i < 6; i += 1) {
        expectCloseNumber(actual.transform[i]!, reference.transform[i]!, `${label} transform[${String(i)}]`);
    }

    const [x0 = 0, y0 = 0, x1 = 0, y1 = 0] = actual.viewBox;
    const samplePdfPoints: ReadonlyArray<readonly [number, number]> = [
        [x0, y0],
        [x1, y0],
        [x0, y1],
        [x1, y1],
        [(x0 + x1) / 2, (y0 + y1) / 2],
        [x0 + (x1 - x0) * 0.23, y0 + (y1 - y0) * 0.71],
        [x0 - 15.5, y1 + 22.25],
    ];

    for (const [px, py] of samplePdfPoints) {
        const [actualVx, actualVy] = actual.convertToViewportPoint(px, py);
        const [refVx, refVy] = reference.convertToViewportPoint(px, py);
        expectCloseNumber(actualVx, refVx, `${label} toViewport(${String(px)},${String(py)}).x`);
        expectCloseNumber(actualVy, refVy, `${label} toViewport(${String(px)},${String(py)}).y`);

        const [actualPx, actualPy] = actual.convertToPdfPoint(actualVx, actualVy);
        const [refPx, refPy] = reference.convertToPdfPoint(refVx, refVy);
        expectCloseNumber(actualPx, refPx, `${label} toPdf(${String(actualVx)},${String(actualVy)}).x`);
        expectCloseNumber(actualPy, refPy, `${label} toPdf(${String(actualVx)},${String(actualVy)}).y`);
        expectCloseNumber(actualPx, px, `${label} roundTrip(${String(px)},${String(py)}).x`);
        expectCloseNumber(actualPy, py, `${label} roundTrip(${String(px)},${String(py)}).y`);
    }
}

describe('createPdfPageViewport', () => {
    let PdfjsPageViewport: TPdfjsPageViewportConstructor;
    let pdfjsLoadingTask: { destroy(): Promise<void> } | null = null;
    let pdfjsDocument: PDFDocumentProxy;

    beforeAll(async () => {
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const pdf = await PDFDocument.create();

        // Page 1: Standard US Letter
        pdf.addPage([612, 792]);

        // Page 2: Non-zero MediaBox/CropBox origin, 90° rotation, UserUnit = 2.5
        const page2 = pdf.addPage([500, 700]);
        page2.setMediaBox(-40, -60, 540, 760);
        page2.setCropBox(25, -15, 420, 610);
        page2.setRotation(degrees(90));
        page2.node.set(PDFName.of('UserUnit'), PDFNumber.of(2.5));

        // Page 3: 270° rotation with positive origin CropBox
        const page3 = pdf.addPage([595.28, 841.89]);
        page3.setCropBox(36, 72, 500, 680);
        page3.setRotation(degrees(270));

        const bytes = await pdf.save();
        const loadingTask = pdfjs.getDocument({
            data: bytes,
            useWorkerFetch: false,
            disableFontFace: true,
        });
        pdfjsLoadingTask = loadingTask;
        pdfjsDocument = await loadingTask.promise;

        const firstPage = await pdfjsDocument.getPage(1);
        const firstViewport = firstPage.getViewport({ scale: 1 });
        PdfjsPageViewport = firstViewport.constructor as TPdfjsPageViewportConstructor;
    });

    afterAll(async () => {
        await pdfjsLoadingTask?.destroy();
        pdfjsLoadingTask = null;
    });

    it('conforms to IPdfViewport and matches real PDF.js page.getViewport across real PDF pages', async () => {
        for (const pageNumber of [1, 2, 3]) {
            const page = await pdfjsDocument.getPage(pageNumber);
            for (const scale of [0.5, 1, 1.39, 2.25]) {
                for (const rotation of [page.rotate, (page.rotate + 90) % 360, (page.rotate + 180) % 360, (page.rotate + 270) % 360]) {
                    for (const dontFlip of [false, true]) {
                        const reference = page.getViewport({ scale, rotation, offsetX: 12.5, offsetY: -8.75, dontFlip });
                        const actual = createPdfPageViewport({
                            viewBox: page.view,
                            userUnit: page.userUnit,
                            scale,
                            rotation,
                            offsetX: 12.5,
                            offsetY: -8.75,
                            dontFlip,
                        });
                        expectViewportsEquivalent(
                            actual,
                            reference,
                            `page=${String(pageNumber)} scale=${String(scale)} rot=${String(rotation)} dontFlip=${String(dontFlip)}`,
                        );
                    }
                }
            }
        }
    });

    it('matches PDF.js PageViewport across rotations, origins, fractional scales, offsets, userUnit, and dontFlip', () => {
        const viewBoxes: ReadonlyArray<readonly [number, number, number, number]> = [
            [0, 0, 612, 792],
            [36, 72, 595.28, 841.89],
            [-120, -45.5, 480, 650.25],
            [-50, 20, 150, 320],
            [200, 300, 10, 20],
        ];
        const rotations = [0, 90, 180, 270, -90, -180, -270, -360, 360, 450, 540, 630];
        const scales = [0.25, 1 / 3, 1, 1.39, 2.75, Math.SQRT2];
        const userUnits = [0.5, 1, 2, 3.25];
        const offsets: ReadonlyArray<readonly [number, number]> = [
            [0, 0],
            [18, -24],
            [-33.5, 41.25],
        ];

        for (const viewBox of viewBoxes) {
            for (const rotation of rotations) {
                for (const dontFlip of [false, true]) {
                    const scale = scales[(Math.abs(rotation) / 90 + (dontFlip ? 1 : 0)) % scales.length]!;
                    const userUnit = userUnits[(Math.abs(rotation) / 90) % userUnits.length]!;
                    const [offsetX, offsetY] = offsets[(Math.abs(rotation) / 90 + (dontFlip ? 2 : 0)) % offsets.length]!;

                    const params: IPdfPageViewportOptions = {
                        viewBox,
                        userUnit,
                        scale,
                        rotation,
                        offsetX,
                        offsetY,
                        dontFlip,
                    };
                    const actual = createPdfPageViewport(params);
                    const reference = new PdfjsPageViewport({
                        viewBox: [...viewBox],
                        userUnit,
                        scale,
                        rotation,
                        offsetX,
                        offsetY,
                        dontFlip,
                    });

                    expectViewportsEquivalent(
                        actual,
                        reference,
                        `vb=[${viewBox.join(',')}] rot=${String(rotation)} scale=${String(scale)} uu=${String(userUnit)} off=[${String(offsetX)},${String(offsetY)}] dontFlip=${String(dontFlip)}`,
                    );
                }
            }
        }

        // Exhaustive scale x userUnit x offset matrix on a non-zero origin page
        for (const scale of scales) {
            for (const userUnit of userUnits) {
                for (const [offsetX, offsetY] of offsets) {
                    const actual = createPdfPageViewport({
                        viewBox: [-25.5, 14.25, 410.75, 680.5],
                        userUnit,
                        scale,
                        rotation: 90,
                        offsetX,
                        offsetY,
                    });
                    const reference = new PdfjsPageViewport({
                        viewBox: [-25.5, 14.25, 410.75, 680.5],
                        userUnit,
                        scale,
                        rotation: 90,
                        offsetX,
                        offsetY,
                    });
                    expectViewportsEquivalent(
                        actual,
                        reference,
                        `matrix scale=${String(scale)} uu=${String(userUnit)} off=[${String(offsetX)},${String(offsetY)}]`,
                    );
                }
            }
        }
    });

    it('matches PDF.js PageViewport.clone defaults and overrides, including dontFlip reset semantics', () => {
        const baseParams = {
            viewBox: [-15, 25, 385, 625],
            userUnit: 1.5,
            scale: 1.25,
            rotation: 90,
            offsetX: 10,
            offsetY: -20,
            dontFlip: true,
        };
        const actualBase = createPdfPageViewport(baseParams);
        const referenceBase = new PdfjsPageViewport({ ...baseParams, viewBox: [...baseParams.viewBox] });

        const cloneCases: ReadonlyArray<IPdfPageViewportCloneOptions | undefined> = [
            undefined,
            {},
            { scale: 2.5 },
            { rotation: 180 },
            { rotation: -90, scale: 0.75 },
            { offsetX: 0, offsetY: 0 },
            { offsetX: -12.5, offsetY: 33.75 },
            { dontFlip: true },
            { dontFlip: false },
            { scale: 1 / 3, rotation: 270, offsetX: 7, offsetY: 9, dontFlip: true },
        ];

        for (const [index, cloneOptions] of cloneCases.entries()) {
            const actualCloned = actualBase.clone(cloneOptions);
            const referenceCloned = referenceBase.clone(cloneOptions);
            expectViewportsEquivalent(actualCloned, referenceCloned, `cloneCase[${String(index)}]`);
            expect(actualCloned).not.toBe(actualBase);
            expect(actualCloned.viewBox).not.toBe(actualBase.viewBox);
        }
    });

    it('defaults userUnit to 1 and offsets to 0, defensively copies viewBox, caches rawDims, and rejects invalid inputs', () => {
        const inputViewBox = [10, 20, 210, 320];
        const viewport = createPdfPageViewport({
            viewBox: inputViewBox,
            scale: 2,
            rotation: 0,
        });
        inputViewBox[0] = 9999;

        expect(viewport.userUnit).toBe(1);
        expect(viewport.offsetX).toBe(0);
        expect(viewport.offsetY).toBe(0);
        expect(viewport.viewBox).toEqual([10, 20, 210, 320]);
        expect(viewport.rawDims).toBe(viewport.rawDims);
        const expectedRawDims: IPdfPageViewportRawDims = {
            pageWidth: 200,
            pageHeight: 300,
            pageX: 10,
            pageY: 20,
        };
        expect(viewport.rawDims).toEqual(expectedRawDims);

        expect(() => createPdfPageViewport({ viewBox: [0, 0, 100], scale: 1, rotation: 0 })).toThrow(RangeError);
        expect(() => createPdfPageViewport({ viewBox: [0, 0, 100, 200], scale: 1, rotation: 45 })).toThrow();
        expect(() => createPdfPageViewport({ viewBox: [0, 0, 100, 200], scale: 1, rotation: Number.NaN })).toThrow();
    });
});
