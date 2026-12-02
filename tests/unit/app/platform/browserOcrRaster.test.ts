import {describe, expect, it} from 'vitest';
import {getDocument, OPS} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {BROWSER_OCR_ANNOTATION_MODE, readPageSourceDpi} from '@app/platform/browser-api/browserOcrRaster';

function buildMinimalPdf(objects: Array<{body: string; stream?: Uint8Array}>): Uint8Array {
    const encoder = new TextEncoder();
    const chunks: Uint8Array[] = [];
    const offsets: number[] = [0];
    let cursor = 0;
    const pushBytes = (bytes: Uint8Array) => {
        chunks.push(bytes);
        cursor += bytes.length;
    };
    const pushText = (text: string) => pushBytes(encoder.encode(text));

    pushText('%PDF-1.5\n%\xFF\xFF\xFF\xFF\n');
    objects.forEach((object, index) => {
        offsets.push(cursor);
        pushText(`${index + 1} 0 obj\n`);
        if (object.stream) {
            pushText(`${object.body}\nstream\n`);
            pushBytes(object.stream);
            pushText('\nendstream\nendobj\n');
        } else {
            pushText(`${object.body}\nendobj\n`);
        }
    });

    const xrefOffset = cursor;
    pushText(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
    for (let index = 1; index <= objects.length; index += 1) {
        pushText(`${String(offsets[index]).padStart(10, '0')} 00000 n \n`);
    }
    pushText(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);

    const output = new Uint8Array(cursor);
    let offset = 0;
    for (const chunk of chunks) {
        output.set(chunk, offset);
        offset += chunk.length;
    }
    return output;
}

function buildNestedFormScanPdf(options: {mode: 'direct' | 'nested' | 'stamp'}): Uint8Array {
    const imageBytes = new Uint8Array(200 * 400).fill(0x80);
    const imageDict = `<< /Type /XObject /Subtype /Image /Width 200 /Height 400 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length ${imageBytes.length} >>`;

    if (options.mode === 'direct') {
        const content = new TextEncoder().encode('q 100 0 0 200 0 0 cm /Im0 Do Q');
        return buildMinimalPdf([
            {body: '<< /Type /Catalog /Pages 2 0 R >>'},
            {body: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'},
            {
                body: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>',
            },
            {body: imageDict, stream: imageBytes},
            {body: `<< /Length ${content.length} >>`, stream: content},
        ]);
    }

    const innerContent = new TextEncoder().encode('q 25 0 0 100 0 0 cm /Im0 Do Q');
    const outerContent = new TextEncoder().encode('/Fx0 Do');
    const innerForm = {
        body: `<< /Type /XObject /Subtype /Form /BBox [0 0 25 100] /Matrix [2 0 0 0.66666667 0 0] /Resources << /XObject << /Im0 4 0 R >> >> /Length ${innerContent.length} >>`,
        stream: innerContent,
    };

    if (options.mode === 'nested') {
        const outerForm = {
            body: `<< /Type /XObject /Subtype /Form /BBox [0 0 50 67] /Matrix [2 0 0 3 0 0] /Resources << /XObject << /Fx0 5 0 R >> >> /Length ${outerContent.length} >>`,
            stream: outerContent,
        };
        const pageContent = new TextEncoder().encode('/Fx0 Do');
        return buildMinimalPdf([
            {body: '<< /Type /Catalog /Pages 2 0 R >>'},
            {body: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'},
            {
                body: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << /XObject << /Fx0 6 0 R >> >> /Contents 7 0 R >>',
            },
            {body: imageDict, stream: imageBytes},
            innerForm,
            outerForm,
            {body: `<< /Length ${pageContent.length} >>`, stream: pageContent},
        ]);
    }

    const appearanceForm = {
        body: `<< /Type /XObject /Subtype /Form /BBox [0 0 50 67] /Matrix [2 0 0 3 0 0] /Resources << /XObject << /Fx0 5 0 R >> >> /Length ${outerContent.length} >>`,
        stream: outerContent,
    };
    const emptyContent = new Uint8Array(0);
    return buildMinimalPdf([
        {body: '<< /Type /Catalog /Pages 2 0 R >>'},
        {body: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'},
        {
            body: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << >> /Contents 7 0 R /Annots [8 0 R] >>',
        },
        {body: imageDict, stream: imageBytes},
        innerForm,
        appearanceForm,
        {body: '<< /Length 0 >>', stream: emptyContent},
        {body: '<< /Type /Annot /Subtype /Stamp /Rect [0 0 50 100] /AP << /N 6 0 R >> >>'},
    ]);
}

async function readPdfjsOperatorList(data: Uint8Array) {
    const loadingTask = getDocument({
        data,
        useSystemFonts: false,
        disableFontFace: true,
        isEvalSupported: false,
    });
    const document = await loadingTask.promise;
    try {
        const page = await document.getPage(1);
        try {
            return await page.getOperatorList({annotationMode: BROWSER_OCR_ANNOTATION_MODE});
        } finally {
            page.cleanup();
        }
    } finally {
        await loadingTask.destroy();
    }
}

describe('browserOcrRaster Form XObject and annotation DPI probes (H1 & H4)', () => {
    it('composes typed-array nested non-commuting Form matrices and restores CTM for following draws', () => {
        // Direct control: 200x400 image drawn at 100x200 pt => 144 DPI.
        const directControl = {
            fnArray: [OPS.save, OPS.transform, OPS.paintImageXObject, OPS.restore],
            argsArray: [[], [100, 0, 0, 200, 0, 0], ['im0', 200, 400], []],
        };
        expect(readPageSourceDpi(directControl, 1)).toBe(144);

        // Nested Float32Array Form matrices with non-commuting order:
        // outer [2, 0, 0, 3, 0, 0] * inner [0, 0.66666667, -2, 0, 0, 0]
        // = [0, 2, -4, 0, 0, 0]; then cm [100, 0, 0, 25, 0, 0]
        // = [0, 200, -100, 0, 0, 0] => scaleX = 200, scaleY = 100.
        // For a 400x200 image: 400*72/200 = 144, 200*72/100 = 144 (reversing multiply order would give 72/288).
        const nestedNonCommuting = {
            fnArray: [
                OPS.paintFormXObjectBegin,
                OPS.paintFormXObjectBegin,
                OPS.save,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.restore,
                OPS.paintFormXObjectEnd,
                OPS.paintFormXObjectEnd,
            ],
            argsArray: [
                [new Float32Array([2, 0, 0, 3, 0, 0]), null],
                [new Float64Array([0, 2 / 3, -2, 0, 0, 0]), null],
                [],
                [100, 0, 0, 25, 0, 0],
                ['im0', 400, 200],
                [],
                [],
                [],
            ],
        };
        expect(readPageSourceDpi(nestedNonCommuting, 1)).toBe(144);

        // Following sibling draw after paintFormXObjectEnd proves CTM restoration:
        // outer Form scales by 4x, then ends; a larger sibling image drawn at [100, 0, 0, 100, 0, 0]
        // must measure 300x300 / 100pt = 216 DPI (not 54 DPI from a leaked 4x Form matrix).
        const siblingAfterForm = {
            fnArray: [
                OPS.paintFormXObjectBegin,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.paintFormXObjectEnd,
                OPS.transform,
                OPS.paintImageXObject,
            ],
            argsArray: [
                [new Float32Array([4, 0, 0, 4, 0, 0]), null],
                [25, 0, 0, 25, 0, 0],
                ['small', 100, 100],
                [],
                [100, 0, 0, 100, 0, 0],
                ['sibling', 300, 300],
            ],
        };
        expect(readPageSourceDpi(siblingAfterForm, 1)).toBe(216);
    });

    it('matches real PDF.js operator lists for nested Form scans (144 DPI) and nested stamp appearances (289 DPI)', async () => {
        const directOps = await readPdfjsOperatorList(buildNestedFormScanPdf({mode: 'direct'}));
        expect(readPageSourceDpi(directOps, 1)).toBe(144);

        const nestedOps = await readPdfjsOperatorList(buildNestedFormScanPdf({mode: 'nested'}));
        const formMatrixArgs = nestedOps.fnArray
            .map((fn, index) => (fn === OPS.paintFormXObjectBegin ? nestedOps.argsArray[index]?.[0] : null))
            .filter(Boolean);
        expect(formMatrixArgs.length).toBe(2);
        expect(formMatrixArgs.every((matrix) => matrix instanceof Float32Array)).toBe(true);
        expect(readPageSourceDpi(nestedOps, 1)).toBe(144);

        const stampOps = await readPdfjsOperatorList(buildNestedFormScanPdf({mode: 'stamp'}));
        expect(stampOps.fnArray).toContain(OPS.beginAnnotation);
        expect(stampOps.fnArray).toContain(OPS.endAnnotation);
        expect(readPageSourceDpi(stampOps, 1)).toBe(289);
    });

    it('handles annotation appearance placement, restores page CTM, and drops unreadable placements', () => {
        // Page has a prior transform, enters an annotation (which resets to page origin * placement * appearance),
        // leaves an unclosed save inside the annotation, then exits and draws a larger page image under the prior transform.
        const stampThenPageDraw = {
            fnArray: [
                OPS.transform,
                OPS.beginAnnotation,
                OPS.save,
                OPS.paintFormXObjectBegin,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.paintFormXObjectEnd,
                OPS.endAnnotation,
                OPS.paintImageXObject,
            ],
            argsArray: [
                [200, 0, 0, 200, 0, 0],
                ['annot1', [0, 0, 50, 100], [0.5, 0, 0, 100 / 201, 0, 0], [2, 0, 0, 3, 0, 0], false],
                [],
                [new Float32Array([2, 0, 0, 2 / 3, 0, 0]), null],
                [25, 0, 0, 100, 0, 0],
                ['stampImg', 200, 400],
                [],
                [],
                // Dominant 600x600 image drawn under restored [200, 0, 0, 200, 0, 0] => 216 DPI.
                ['pageImg', 600, 600],
            ],
        };
        expect(readPageSourceDpi(stampThenPageDraw, 1)).toBe(216);

        // Unreadable annotation placement produces no DPI candidate.
        const unreadablePlacementOnly = {
            fnArray: [OPS.beginAnnotation, OPS.transform, OPS.paintImageXObject, OPS.endAnnotation],
            argsArray: [
                ['annotBad', [0, 0, 50, 100], [Number.NaN, 0, 0, 1, 0, 0], [1, 0, 0, 1, 0, 0], false],
                [100, 0, 0, 100, 0, 0],
                ['badImg', 200, 200],
                [],
            ],
        };
        expect(readPageSourceDpi(unreadablePlacementOnly, 1)).toBeUndefined();

        // Following page draw after an unreadable annotation still resolves under the restored page CTM.
        const unreadablePlacementThenPageDraw = {
            fnArray: [OPS.transform, OPS.beginAnnotation, OPS.paintImageXObject, OPS.endAnnotation, OPS.paintImageXObject],
            argsArray: [
                [100, 0, 0, 100, 0, 0],
                ['annotBad', [0, 0, 50, 100], null, [1, 0, 0, 1, 0, 0], false],
                ['badImg', 1000, 1000],
                [],
                ['pageImg', 200, 200],
            ],
        };
        expect(readPageSourceDpi(unreadablePlacementThenPageDraw, 1)).toBe(144);
    });
});
