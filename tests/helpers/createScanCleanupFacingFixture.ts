import { decodePng as decode, encodePng as encode } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, StandardFonts, type PDFImage } from 'pdf-lib';

export const FACING_FIXTURE_DPI = 150;
export const FACING_FIXTURE_INDEX = 1;
export const FACING_FIXTURE_PLATE = 6;
const FACING_FIXTURE_PAGES = 7;

export async function createScanCleanupFacingFixture(pageScale = 1) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const leaf = 750;
    const width = 2 * leaf;
    const height = 1_100;
    const points = (72 * pageScale) / FACING_FIXTURE_DPI;
    const rasterWidth = Math.round(width * pageScale);
    const rasterHeight = Math.round(height * pageScale);
    let trainingImage: PDFImage | undefined;
    for (let source = 1; source <= FACING_FIXTURE_PAGES; source += 1) {
        const page = pdf.addPage([width * points, height * points]);
        const trainingSpread = source !== FACING_FIXTURE_INDEX && source !== FACING_FIXTURE_PLATE && source !== FACING_FIXTURE_PAGES;
        if (trainingSpread && trainingImage) {
            page.drawImage(trainingImage, { x: 0, y: 0, width: width * points, height: height * points });
            continue;
        }
        const raster = new Uint8Array(rasterWidth * rasterHeight).fill(255);
        const rect = (x: number, y: number, w: number, h: number, shade = 22) => {
            const left = Math.round(x * pageScale);
            const right = Math.round((x + w) * pageScale);
            const bottom = Math.round((y + h) * pageScale);
            for (let row = Math.round(y * pageScale); row < bottom; row += 1) {
                raster.fill(shade, row * rasterWidth + left, row * rasterWidth + right);
            }
        };
        const line = (x: number, y: number, columns: number) => {
            for (let column = 0; column < columns; column += 1) {
                const stem = x + column * 20;
                const punctuation = column % 7 === 6;
                rect(stem, y + (punctuation ? 8 : column % 4), punctuation ? 4 : 7, punctuation ? 4 : 13);
                if (!punctuation) {
                    rect(stem + 7, y + 8, 6 + (column % 3), 4);
                }
            }
        };
        for (const side of [0, leaf]) {
            if (source === FACING_FIXTURE_PAGES) {
                if (side === 0) {
                    line(270, 405, 11);
                    line(300, 467, 8);
                }
                continue;
            }
            if (source === FACING_FIXTURE_PLATE && side === leaf) {
                // The bordered plate starts immediately on the right of the fold.
                rect(leaf + 12, 260, 481, 6);
                rect(leaf + 12, 721, 481, 6);
                rect(leaf + 12, 260, 6, 467);
                rect(leaf + 487, 260, 6, 467);
                for (let band = 0; band < 8; band += 1) {
                    rect(leaf + 42, 306 + band * 49, 410, 28, 70 + band * 16);
                }
                line(leaf + 16, 755, 9);
                continue;
            }
            line(side + 325, 125, 6);
            for (let row = 0; row < 16; row += 1) {
                const narrow = source === FACING_FIXTURE_INDEX && side === 0;
                line(side + 125, 210 + row * 42, (narrow ? 9 : 25) - (row % 5 === 4 ? 3 : 0));
            }
        }
        // A slanted acquisition rail has almost the height of the source;
        // the authored plate border is shorter and closed on both ends.
        if (source === FACING_FIXTURE_INDEX) {
            for (let row = 6; row < height - 10; row += 1) {
                rect(leaf - 14 + Math.floor(row / 70), row, 5, 1);
            }
        }
        const image = await pdf.embedPng(encode({ width: rasterWidth, height: rasterHeight, channels: 1, data: raster }));
        if (trainingSpread) {
            trainingImage = image;
        }
        page.drawImage(image, { x: 0, y: 0, width: width * points, height: height * points });
        if (source === FACING_FIXTURE_PLATE) {
            page.drawText('Vat. plate IX', {
                x: (leaf + 16) * points,
                y: (height - 765) * points,
                font,
                size: 7,
            });
            page.drawText('Outside original clip', {
                x: (leaf + 40) * points,
                y: 18,
                font,
                size: 7,
                opacity: 0,
            });
        }
    }
    return Buffer.from(await pdf.save());
}

/** Detection can finish while the calibrated replacement for the displayed frame is still decoding. */
export function isScanCleanupFacingPreviewReady(pageNumber: number) {
    const images = [...document.querySelectorAll<HTMLImageElement>('.cleaned-outputs img.preview-pixel')];
    return (
        images.length === 2 &&
        images.every(
            (image) => image.complete && image.naturalWidth > 0 && image.alt.startsWith(`Cleaned scan preview for page ${pageNumber},`),
        ) &&
        document.querySelector('.preview-viewport-caption[data-canvas-notice=""]') !== null &&
        !document.querySelector(
            '.refresh-indicator, .preview-loading, .page-loading-overlay, .preview-refresh-error, .preview-message.is-error, .cutter-stage.is-stale-content',
        )
    );
}

/** Compose the displayed pixels using the actual image and clip rectangles. */
export function readScanCleanupFacingPreview() {
    return [...document.querySelectorAll<HTMLElement>('.cleaned-outputs [data-output-half]')].map((area) => {
        const frame = area.querySelector<HTMLElement>('.uniform-canvas')!;
        const image = area.querySelector<HTMLImageElement>('img.preview-pixel:not(.is-outgoing):not(.is-incoming)')!;
        const frameRect = frame.getBoundingClientRect();
        const rect = image.getBoundingClientRect();
        const clip = image.parentElement!.getBoundingClientRect();
        const canvas = document.createElement('canvas');
        canvas.width = Number(frame.dataset.frameWidth);
        canvas.height = Number(frame.dataset.frameHeight);
        const context = canvas.getContext('2d')!;
        const sx = canvas.width / frameRect.width;
        const sy = canvas.height / frameRect.height;
        context.fillStyle = 'white';
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.beginPath();
        context.rect((clip.left - frameRect.left) * sx, (clip.top - frameRect.top) * sy, clip.width * sx, clip.height * sy);
        context.clip();
        context.drawImage(image, (rect.left - frameRect.left) * sx, (rect.top - frameRect.top) * sy, rect.width * sx, rect.height * sy);
        return {
            half: area.dataset.outputHalf,
            png: canvas.toDataURL().split(',')[1]!,
            dpi: Number(frame.dataset.renderDpi),
        };
    });
}

export function facingInk(png: Uint8Array, dpi: number) {
    const raster = decode(png);
    const rows: Array<{ y: number; left: number; right: number }> = [];
    const columns = new Uint16Array(raster.width);
    for (let y = 0; y < raster.height; y += 1) {
        let left = raster.width;
        let right = 0;
        let count = 0;
        for (let x = 0; x < raster.width; x += 1) {
            if (raster.data[(y * raster.width + x) * raster.channels]! < 100) {
                left = Math.min(left, x);
                right = x;
                count += 1;
                columns[x]! += 1;
            }
        }
        if (count >= 8) {
            rows.push({ y, left, right });
        }
    }
    const first = rows[0];
    const body = rows.findIndex((row, index) => index > 0 && row.y - rows[index - 1]!.y > dpi / 12);
    const head = body === -1 ? rows : rows.slice(0, body);
    const tallestColumnShare = Math.max(...columns) / raster.height;
    const pt = 72 / dpi;
    return {
        bodyX: rows[body] === undefined ? null : Math.min(...rows.slice(body, body + 6).map((row) => row.left)) * pt,
        headX:
            first === undefined ? null : ((Math.min(...head.map((row) => row.left)) + Math.max(...head.map((row) => row.right))) * pt) / 2,
        headY: first === undefined ? null : first.y * pt,
        tallestColumnShare,
    };
}
