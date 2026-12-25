import { readFile, writeFile } from 'node:fs/promises';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { PDFDocument, PDFName, PDFNumber, PDFString, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';

export const EXACT_PAGE_GEOMETRY_TABLE_SCHEMA = v.object({
    pageCount: v.number(),
    pages: v.array(
        v.object({
            pageNumber: v.number(),
            xPoints: v.number(),
            yPoints: v.number(),
            widthPoints: v.number(),
            heightPoints: v.number(),
            rotation: v.number(),
            userUnit: v.number(),
        }),
    ),
});

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

interface IMarkerSpec {
    x: number;
    y: number;
    width: number;
    height: number;
    color: IRgbColor;
}

interface ITestPageSpec {
    mediaBox: [number, number, number, number];
    cropBox?: [number, number, number, number];
    rotation?: number;
    realRotation?: '90.0' | '0.0';
    parentRotation?: number;
    userUnit?: number;
    markers?: IMarkerSpec[];
    annotation?: boolean;
    embeddedImage?: {
        widthPx: number;
        heightPx: number;
        x: number;
        y: number;
        width: number;
        height: number;
        color: string;
        noisy?: boolean;
    };
}

export async function buildCroppedFixturePdf(outputPath: string, pages: readonly ITestPageSpec[]) {
    const pdf = await PDFDocument.create();
    for (const spec of pages) {
        const [mx0, my0, mx1, my1] = spec.mediaBox;
        const page = pdf.addPage([mx1 - mx0, my1 - my0]);
        page.setMediaBox(mx0, my0, mx1 - mx0, my1 - my0);
        if (spec.cropBox) {
            const [cx0, cy0, cx1, cy1] = spec.cropBox;
            page.setCropBox(cx0, cy0, cx1 - cx0, cy1 - cy0);
        }
        if (spec.parentRotation !== undefined) {
            pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(spec.parentRotation));
        }
        if (spec.realRotation === '90.0') {
            // 4-byte placeholder replaced in-place with "90.0" to keep every xref offset exact.
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        } else if (spec.realRotation === '0.0') {
            // 3-byte placeholder replaced in-place with "0.0" to keep every xref offset exact.
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
        } else if (spec.rotation !== undefined && spec.rotation !== 0) {
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(spec.rotation));
        }
        if (spec.userUnit !== undefined && spec.userUnit !== 1) {
            page.node.set(PDFName.of('UserUnit'), PDFNumber.of(spec.userUnit));
        }
        // Paint light background across the full MediaBox so markers stand out cleanly.
        page.drawRectangle({
            x: mx0,
            y: my0,
            width: mx1 - mx0,
            height: my1 - my0,
            color: rgb(0.96, 0.96, 0.96),
        });
        if (spec.embeddedImage) {
            const canvas = createCanvas(spec.embeddedImage.widthPx, spec.embeddedImage.heightPx);
            const ctx = canvas.getContext('2d');
            let embedded;
            if (spec.embeddedImage.noisy) {
                const img = ctx.createImageData(canvas.width, canvas.height);
                let seed = 0x12345678;
                for (let i = 0; i < img.data.length; i += 4) {
                    seed = (seed * 1664525 + 1013904223) >>> 0;
                    img.data[i] = 200 + (seed & 47);
                    img.data[i + 1] = 200 + ((seed >>> 8) & 47);
                    img.data[i + 2] = 200 + ((seed >>> 16) & 47);
                    img.data[i + 3] = 255;
                }
                ctx.putImageData(img, 0, 0);
                // Quality-100 JPEG is large on disk, so raster re-encode at Q60 strictly shrinks it.
                embedded = await pdf.embedJpg(canvas.toBuffer('image/jpeg', 100));
            } else {
                ctx.fillStyle = spec.embeddedImage.color;
                ctx.fillRect(0, 0, canvas.width, canvas.height);
                embedded = await pdf.embedPng(canvas.toBuffer('image/png'));
            }
            page.drawImage(embedded, {
                x: spec.embeddedImage.x,
                y: spec.embeddedImage.y,
                width: spec.embeddedImage.width,
                height: spec.embeddedImage.height,
            });
        }
        for (const marker of spec.markers ?? []) {
            page.drawRectangle({
                x: marker.x,
                y: marker.y,
                width: marker.width,
                height: marker.height,
                color: rgb(marker.color.r / 255, marker.color.g / 255, marker.color.b / 255),
            });
        }
        if (spec.annotation) {
            const annotRef = pdf.context.register(
                pdf.context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Text'),
                    Rect: [mx0 + 20, my0 + 20, mx0 + 44, my0 + 44],
                    Contents: PDFString.of('Preserved WS-14a note'),
                }),
            );
            page.node.set(PDFName.of('Annots'), pdf.context.obj([annotRef]));
        }
    }
    const hasRealRotation = pages.some((spec) => spec.realRotation !== undefined);
    const savedBytes = await pdf.save(hasRealRotation ? { useObjectStreams: false } : undefined);
    if (hasRealRotation) {
        const buffer = Buffer.from(savedBytes);
        const replacements: Array<[Buffer, Buffer]> = [
            [Buffer.from('/Rotate 4500', 'ascii'), Buffer.from('/Rotate 90.0', 'ascii')],
            [Buffer.from('/Rotate 450', 'ascii'), Buffer.from('/Rotate 0.0', 'ascii')],
        ];
        let count = 0;
        for (const [placeholder, replacement] of replacements) {
            let offset = buffer.indexOf(placeholder);
            while (offset !== -1) {
                replacement.copy(buffer, offset);
                count += 1;
                offset = buffer.indexOf(placeholder, offset + placeholder.length);
            }
        }
        if (!count) {
            throw new Error('No /Rotate placeholder was replaced');
        }
        await writeFile(outputPath, buffer);
        return outputPath;
    }
    await writeFile(outputPath, savedBytes);
    return outputPath;
}

export async function decodeImageRgba(imagePath: string) {
    const bytes = await readFile(imagePath);
    if (imagePath.endsWith('.png')) {
        const png = decodePng(bytes);
        return {
            width: png.width,
            height: png.height,
            samplePixel: (x: number, y: number): IRgbColor => {
                const px = Math.max(0, Math.min(png.width - 1, Math.floor(x)));
                const py = Math.max(0, Math.min(png.height - 1, Math.floor(y)));
                const offset = (py * png.width + px) * png.channels;
                return {
                    r: png.data[offset]!,
                    g: png.data[offset + 1]!,
                    b: png.data[offset + 2]!,
                };
            },
        };
    }
    const img = await loadImage(bytes);
    const canvas = createCanvas(img.width, img.height);
    const ctx = canvas.getContext('2d');
    ctx.drawImage(img, 0, 0);
    const data = ctx.getImageData(0, 0, img.width, img.height).data;
    return {
        width: img.width,
        height: img.height,
        samplePixel: (x: number, y: number): IRgbColor => {
            const px = Math.max(0, Math.min(img.width - 1, Math.floor(x)));
            const py = Math.max(0, Math.min(img.height - 1, Math.floor(y)));
            const offset = (py * img.width + px) * 4;
            return {
                r: data[offset]!,
                g: data[offset + 1]!,
                b: data[offset + 2]!,
            };
        },
    };
}
