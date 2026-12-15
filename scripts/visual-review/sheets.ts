import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { chunk } from 'es-toolkit/array';
import type { TReviewRow } from './compare';

/** Keep variants of a single screen together. A single environment gets overview sheets. */
export function groupSheets(rows: readonly TReviewRow[]) {
    const locales = new Set(rows.map((row) => row.locale));
    const profiles = new Set(rows.map((row) => row.profile.id));
    const groups = Map.groupBy(rows, (row) => {
        if (locales.size > 1) {
            return `${row.state}--${row.profile.id}`;
        }
        return profiles.size > 1 ? row.state : 'overview';
    });
    return [...groups.entries()].flatMap(([key, group]) =>
        chunk(group, 9).map((tiles, i) => ({
            file: `sheets/${key}-${i + 1}.png`,
            tiles,
        })),
    );
}

async function drawSheet(out: string, tiles: TReviewRow[]) {
    const portrait = tiles.every(({ profile }) => profile.height > profile.width);
    const width = portrait ? 390 : 720;
    const height = portrait ? 844 : Math.min(540, Math.max(...tiles.map(({ profile: p }) => Math.round((width * p.height) / p.width))));
    const cols = Math.ceil(Math.sqrt(tiles.length));
    const gutter = 20;
    const header = 52;
    const canvas = createCanvas(gutter + cols * (width + gutter), gutter + Math.ceil(tiles.length / cols) * (height + header + gutter));
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#e5eaf0';
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.imageSmoothingQuality = 'high';
    for (const [i, row] of tiles.entries()) {
        const x = gutter + (i % cols) * (width + gutter);
        const y = gutter + Math.floor(i / cols) * (height + header + gutter);
        ctx.fillStyle = '#f8fafc';
        ctx.fillRect(x, y, width, height + header);
        ctx.fillStyle = '#172a42';
        ctx.fillRect(x, y, width, header);
        ctx.fillStyle = '#ffffff';
        ctx.font = 'bold 20px sans-serif';
        ctx.textAlign = 'left';
        ctx.fillText(row.id, x + 14, y + 33, width - 140);
        const badge = !row.image ? 'FAILED' : row.notes.length ? 'REVIEW' : row.comparison?.status.toUpperCase();
        if (badge) {
            ctx.textAlign = 'right';
            ctx.font = 'bold 14px sans-serif';
            ctx.fillStyle = badge === 'IDENTICAL' ? '#c1dbed' : '#ffcf80';
            ctx.fillText(badge, x + width - 14, y + 31, 104);
        }
        if (row.image) {
            const image = await loadImage(join(out, row.image));
            const scale = Math.min(width / image.width, height / image.height);
            const w = Math.round(image.width * scale),
                h = Math.round(image.height * scale);
            ctx.drawImage(image, x + Math.floor((width - w) / 2), y + header + Math.floor((height - h) / 2), w, h);
        } else {
            ctx.fillStyle = '#832a13';
            ctx.textAlign = 'center';
            ctx.font = '18px sans-serif';
            ctx.fillText('Capture failed. See the review log.', x + width / 2, y + header + height / 2, width - 30);
        }
    }
    return canvas.encode('png');
}

export async function writeSheets(out: string, rows: readonly TReviewRow[]) {
    const sheets = [];
    for (const { file, tiles } of groupSheets(rows)) {
        await writeFile(join(out, file), await drawSheet(out, tiles));
        sheets.push({ file, ids: tiles.map((tile) => tile.id) });
    }
    return sheets;
}
