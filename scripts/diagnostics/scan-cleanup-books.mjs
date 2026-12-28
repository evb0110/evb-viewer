import { createCanvas, GlobalFonts, loadImage } from '@napi-rs/canvas';
import { PDFDocument, PDFHexString, PDFOperator, PDFOperatorNames, PDFName } from 'pdf-lib';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

const radians = Math.PI / 180;
const height = 720;

// Record the actual glyph pixels before adding scanner defects. Each group
// must survive independently, including each digit and each patch of a plate.
/** @typedef {{points:number[],ink?:number,tone?:number|undefined}} Group */
/** @typedef {{groups:Group[],kind:string,offset:number}} Leaf */
/** @param {number} width @param {number} page @param {boolean} rtl @param {string} kind @param {()=>number} random */
function leaf(width, page, rtl, kind, random) {
    const canvas = createCanvas(width, height);
    const ctx = canvas.getContext('2d');
    /** @type {Group[]} */
    const groups = [];
    /** @param {number} x @param {number} y @param {number} w @param {number} h @param {number} [tone] */
    function capture(x, y, w, h, tone) {
        const data = ctx.getImageData(x, y, w, h).data;
        const points = [];
        for (let i = 0; i < w * h; i++) {
            if ((data[i * 4 + 3] ?? 0) >= 150) {
                points.push(x + (i % w), y + Math.floor(i / w));
            }
        }
        if (!points.length) {
            throw new Error('Empty generated mark');
        }
        groups.push({ points, tone, ink: data[4 * ((points[1] ?? y) - y) * w + 4 * ((points[0] ?? x) - x)] ?? 0 });
    }
    ctx.font = '17px ScanFixture';
    const lines = [];
    const words =
        kind === 'arabic'
            ? ['سلام', 'كتاب', 'شمس', 'ماء', 'نور']
            : rtl
              ? ['שלום', 'ספר', 'שמש', 'מים', 'אור']
              : ['paper', 'lines', 'morning', 'book', 'summer'];
    if (!['blank', 'dust', 'dot'].includes(kind)) {
        for (let y = 75; y < 650; y += 27) {
            if (kind === 'plate' && y >= 210 && y <= 430) {
                continue;
            }
            let line = '';
            const limit = width - 100 - random() * 80;
            while (ctx.measureText(line).width < limit) {
                line += words[Math.floor(random() * words.length)] + ' ';
            }
            if (kind === 'quotations' && y === 75) {
                line = 'book ספר';
            }
            lines.push({ line, y });
            ctx.fillText(line, 36, y);
            capture(0, y - 20, width, 26);
        }
        ctx.fillStyle = kind === 'faint' ? '#999' : 'black';
        for (const [i, digit] of [...String(page || '')].entries()) {
            const x = width / 2 + i * 16;
            ctx.fillText(digit, x, 690);
            capture(x, 670, 15, 24);
        }
    }
    if (kind === 'plate') {
        for (let i = 0; i < 8; i++) {
            const x = 80 + 40 * i;
            const tone = 35 + 25 * i;
            ctx.fillStyle = 'rgb(' + [tone, tone, tone].join(',') + ')';
            ctx.fillRect(x, 210, 40, 190);
            capture(x, 210, 40, 190, tone);
        }
    }
    if (kind === 'dot') {
        ctx.fillRect(260, 350, 5, 5);
        capture(260, 350, 5, 5);
    }
    return { canvas, groups, kind, lines };
}

/** @param {string} root @param {number} seed */
export async function generatedBooks(root, seed, orderOnly = false) {
    let state = seed;
    const random = () => (state = (Math.imul(state, 1664525) + 1013904223) >>> 0) / 2 ** 32;
    if (!GlobalFonts.has('ScanFixture') && !GlobalFonts.registerFromPath('public/fonts/annotation/DejaVuSans.ttf', 'ScanFixture')) {
        throw new Error('Missing fixture font');
    }
    const books = [];
    const layered = ['hebrew-text', 'arabic', 'facing', 'quotations', 'titles', 'latin-text'];
    for (const name of ['copy', 'hebrew', 'camera', 'mixed', 'clean', ...(orderOnly ? layered : ['divider'])]) {
        const rtl = ['hebrew', 'hebrew-text', 'arabic', 'titles'].includes(name);
        const divider = name === 'divider';
        const spread = layered.includes(name) || rtl || name === 'copy' || divider;
        const pdf = await PDFDocument.create();
        const sheets = [];
        for (let i = 0; i < (spread ? 10 : 20); i++) {
            const mixed = name === 'mixed';
            const kind = mixed ? (['blank', 'dust', 'dot', 'plate', 'foldout', 'plate'][i] ?? (i === 14 ? 'faint' : 'text')) : name;
            const w = divider ? 425 : kind === 'foldout' ? 960 : mixed && i % 3 === 0 ? 440 : 500;
            const width = spread ? w * 2 : w;
            const dpi = mixed && i % 4 === 2 ? 210 : 150;
            const tilt = name === 'camera' ? random() * 5 - 2.5 : 0;
            const canvas = createCanvas(width, height);
            const ctx = canvas.getContext('2d');
            const paper = ctx.createLinearGradient(0, 0, width, height);
            paper.addColorStop(0, name === 'camera' ? '#aaa' : 'white');
            paper.addColorStop(1, 'white');
            ctx.fillStyle = paper;
            ctx.fillRect(0, 0, width, height);
            ctx.fillStyle = '#222';
            if (divider) {
                const bar = [7, 10, 15][i % 3] ?? 10;
                for (let y = 0; y < height; y++) {
                    if (i % 2 === 0 || y % 120 < 111) {
                        ctx.fillRect(w - Math.floor(bar / 2) + Math.round((y - height / 2) * (i % 3 === 2 ? 0.02618 : 0)), y, bar, 1);
                    }
                }
            } else if (spread) {
                ctx.fillRect(w - 5, 0, 10, height);
                ctx.fillRect(0, 0, 4, height);
            }
            if (kind === 'dust') {
                for (let n = 0; n < 50; n++) {
                    ctx.fillRect(random() * w, random() * height, 2, 2);
                }
            }
            ctx.translate(width / 2, height / 2);
            ctx.rotate(tilt * radians);
            ctx.translate(-width / 2, -height / 2);
            const leaves = [];
            const pageOut = pdf.addPage([(width * 72) / dpi, (height * 72) / dpi]);
            for (let side = 0; side < (spread ? 2 : 1); side++) {
                const page = name === 'titles' && i === 0 ? 0 : spread ? 2 * i + 1 + (rtl ? 1 - side : side) : i + 1;
                const { canvas: ink, groups, lines } = leaf(w, page, rtl || (name === 'facing' && side === 1), kind, random);
                if (layered.includes(name)) {
                    for (const { line, y } of lines) {
                        pageOut.pushOperators(
                            PDFOperator.of(PDFOperatorNames.BeginMarkedContentSequence, [
                                PDFName.of('Span'),
                                pdf.context.obj({ ActualText: PDFHexString.fromText(line) }).toString(),
                            ]),
                        );
                        pageOut.drawText('x', { size: 7, x: ((w * side + 36) * 72) / dpi, y: ((height - y) * 72) / dpi, opacity: 0 });
                        pageOut.pushOperators(PDFOperator.of(PDFOperatorNames.EndMarkedContent));
                    }
                    if (page && name !== 'hebrew-text') {
                        pageOut.drawText(String(page), { size: 7, x: (w * (side + 0.5) * 72) / dpi, y: (30 * 72) / dpi, opacity: 0 });
                    }
                }
                ctx.drawImage(ink, w * side, 0);
                leaves.push({ groups, offset: w * side, kind });
            }
            const image = await pdf.embedPng(canvas.toBuffer('image/png'));
            const size = image.scale(72 / dpi);
            pageOut.drawImage(image, size);
            sheets.push({ layout: spread ? 'two-page-spread' : 'single-uncut-page', dimensions: [width, height], tilt, rtl, leaves });
        }
        const path = join(root, name + seed + '.pdf');
        await writeFile(path, await pdf.save());
        books.push({ name, path, sheets, seed });
    }
    return orderOnly ? books.filter((book) => book.sheets[0]?.leaves.length === 2) : books;
}

/** @typedef {{inputWidthPx:number,inputHeightPx:number,outputWidthPx:number,outputHeightPx:number,canvasWidthPx:number,canvasHeightPx:number,placementOffsetXPx:number,placementOffsetYPx:number,matchedCanvasContentWidthPx?:number,matchedCanvasContentHeightPx?:number,intrinsicRasterWidthPx?:number,intrinsicRasterHeightPx?:number,dewarped?:boolean,forwardTransform:{matrix:number[][]}}} Geometry */
/**
 * @param {{dimensions:number[],id?:string,tilt:number}} sheet
 * @param {Leaf} leaf
 * @param {{angle:number, semanticMode:string, renderGeometry:Geometry, letter?:number|null, resized?:boolean, shifted?:boolean, clipped?:boolean, erased?:boolean, toneLost?:boolean, margins?:boolean, narrowInput?:boolean, leftover?:boolean, inspected?:boolean}} row
 * @param {{pixels:Uint8Array,width:number}} raster
 * @param {[number,number]} box
 */
export function inspect(sheet, leaf, row, { pixels, width }, box) {
    const g = row.renderGeometry;
    if (!g.forwardTransform || g.dewarped || !row.semanticMode) {
        throw new Error('Incomplete geometry or mode');
    }
    const [a, b] = g.forwardTransform.matrix.map(([x = NaN, y = NaN, z = NaN]) => ({ x, y, z }));
    const [w, h] = sheet.dimensions;
    if (!w || !h || !a || !b) {
        throw new Error('Incomplete transform');
    }
    const sx = (g.matchedCanvasContentWidthPx ?? g.outputWidthPx) / (g.intrinsicRasterWidthPx ?? g.outputWidthPx);
    const sy = (g.matchedCanvasContentHeightPx ?? g.outputHeightPx) / (g.intrinsicRasterHeightPx ?? g.outputHeightPx);
    const H = pixels.length / width;
    const angle = sheet.id ? 0 : sheet.tilt * radians;
    const cos = Math.cos(angle),
        sin = Math.sin(angle);
    const scale = (sy * box[1]) / g.canvasHeightPx;
    row.letter = leaf.groups.length && leaf.kind !== 'dot' ? (scale * Math.hypot(b.x, b.y) * g.inputHeightPx) / h : null;
    if (!Number.isFinite(sx + sy + scale + row.angle + (row.letter ?? 0) + a.x + a.y + a.z + b.z) || row.angle == null) {
        throw new Error('Invalid geometry');
    }
    if (leaf.kind === 'clean') {
        row.resized = box.some((side, i) => Math.abs(side - ((i ? h : w) * 72) / 150) > 1);
    }
    const mask = new Uint8Array(pixels.length);
    const radius = 3;
    let left = Infinity,
        top = Infinity,
        right = Infinity,
        bottom = Infinity;
    let minX = width,
        minY = H,
        maxX = 0,
        maxY = 0;
    for (const { points, tone, ink = 0 } of leaf.groups) {
        let darkest = 255,
            hits = 0,
            sum = 0;
        for (let j = 0; j < points.length; j += 2) {
            const x = (points[j] ?? NaN) + leaf.offset + 0.5 - w / 2,
                y = (points[j + 1] ?? NaN) + 0.5 - h / 2;
            if (leaf.kind === 'clean') {
                left = Math.min(left, w / 2 + x);
                top = Math.min(top, h / 2 + y);
                right = Math.min(right, w / 2 - x);
                bottom = Math.min(bottom, h / 2 - y);
            }
            const u = ((x * cos - y * sin + w / 2) * g.inputWidthPx) / w;
            const v = ((x * sin + y * cos + h / 2) * g.inputHeightPx) / h;
            const px = Math.floor(((g.placementOffsetXPx + sx * (a.x * u + a.y * v + a.z)) * width) / g.canvasWidthPx);
            const py = Math.floor(((g.placementOffsetYPx + sy * (b.x * u + b.y * v + b.z)) * H) / g.canvasHeightPx);
            if (
                leaf.kind === 'clean' &&
                (Math.abs(px - (u * width) / g.inputWidthPx) > radius || Math.abs(py - (v * H) / g.inputHeightPx) > radius)
            ) {
                row.shifted = true;
            }
            if (px < 0 || px >= width || py < 0 || py >= H) {
                row.clipped = true;
                continue;
            }
            minX = Math.min(minX, px);
            maxX = Math.max(maxX, px);
            minY = Math.min(minY, py);
            maxY = Math.max(maxY, py);
            sum += pixels[py * width + px] ?? 255;
            let found = false;
            for (let iy = Math.max(0, py - radius); iy <= Math.min(H - 1, py + radius); iy++) {
                for (let ix = Math.max(0, px - radius); ix <= Math.min(width - 1, px + radius); ix++) {
                    mask[iy * width + ix] = 1;
                    const sample = pixels[iy * width + ix] ?? 255;
                    darkest = Math.min(darkest, sample);
                    found ||= sample < (tone == null ? 190 : 240);
                }
            }
            if (found) {
                hits++;
            }
        }
        if ((tone == null || tone < 190) && hits < (0.9 * points.length) / 2) {
            row.erased = true;
        }
        if (tone != null ? Math.abs(sum / (points.length / 2) - tone) > 35 : hits && darkest > ink + 48) {
            row.toneLost = true;
        }
    }
    // Allow one millimetre of rounding on the default five millimetre margins.
    const mm = 25.4 / 72;
    // For clean originals compare each margin against its own input, so a
    // narrow right margin cannot hide new damage on the left. Allow one
    // output sample for rounding. Other fixture families keep the 4 mm test.
    const dx = (box[0] * mm) / width,
        dy = (box[1] * mm) / H;
    const original = [left, top, right, bottom].map((distance) => (distance * 25.4) / 150);
    row.narrowInput = original.some((distance) => distance < 4);
    row.margins =
        leaf.groups.length > 0 &&
        [minX, minY, width - 1 - maxX, H - 1 - maxY].some((distance, i) => {
            const step = i % 2 ? dy : dx;
            return distance * step < 4 && (distance + 1) * step < (original[i] ?? Infinity);
        });
    let outside = 0,
        paper = 0,
        background = 0;
    for (let i = 0; i < pixels.length; i++) {
        if (!mask[i]) {
            const gray = pixels[i] ?? 255;
            outside += Number(gray < 150);
            paper += gray;
            background++;
        }
    }
    if (leaf.kind !== 'plate' && leaf.groups.length && paper < 245 * background) {
        row.toneLost = true;
    }
    row.leftover = outside >= 12;
    row.inspected = true;
}

// The older harness paints glyphs directly on the tilted grid. These bounds
// and ink levels come from synthetic_fixtures in the harness's corpus.rs.
/** @param {{id:string,dimensions:[number,number],layout:string,tone:boolean,leaves?:Leaf[],tilt?:number}} sheet @param {Buffer} png */
export async function labelSynthetic(sheet, png) {
    const {
        id,
        dimensions: [w, h],
    } = sheet;
    const ctx = createCanvas(w, h).getContext('2d');
    ctx.drawImage(await loadImage(png), 0, 0);
    const data = ctx.getImageData(0, 0, w, h).data;
    const maps = Array.from({ length: sheet.layout === 'two-page-spread' ? 2 : 1 }, () => new Map());
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const value = data[4 * (y * w + x)] ?? 255;
            if (id === 'synthetic-border-noise-black-edges' && (x < 40 || y < 7 || x >= w - 9)) {
                continue;
            }
            if (id === 'synthetic-page-with-offcut' && x >= 678) {
                continue;
            }
            const picture =
                sheet.tone && (id === 'synthetic-halftone-photo' ? x >= 160 && x < 560 && y >= 430 && y < 720 : value < 253 && y < 852);
            if (!picture && value >= (id === 'synthetic-faint-pencil' ? 205 : 120)) {
                continue;
            }
            const map = maps[Number(maps.length === 2 && x >= w / 2)];
            if (!map) {
                throw new Error('Missing leaf');
            }
            const key = picture
                ? 'tone' + Math.floor(x / 60) + '-' + Math.floor(y / 60) + '-' + Math.floor(value / 32)
                : Math.floor(y / 20) * w + Math.floor(x / 12);
            if (!map.has(key)) {
                map.set(key, { points: [], ink: value, tone: picture ? value : undefined });
            }
            map.get(key).points.push(x, y);
        }
    }
    sheet.leaves = maps.map((map) => ({ offset: 0, kind: sheet.tone ? 'plate' : 'text', groups: [...map.values()] }));
    sheet.tilt ??= 0;
}
