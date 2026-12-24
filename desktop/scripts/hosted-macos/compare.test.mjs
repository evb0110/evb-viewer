import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createCanvas, ImageData } from '@napi-rs/canvas';
import { operation } from './operation.mjs';

const here = fileURLToPath(new URL('.', import.meta.url));

// The screenshot and replay trace agree, even when the screen content is
// displaced. Only an expectation outside that shared transform can see it.
test('zoom replay rejects common page placement errors', (t) => {
    const dir = mkdtempSync(join(tmpdir(), 'hosted-placement-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    execFileSync(process.execPath, [join(here, 'fixtures.mjs'), dir]);
    const slice = JSON.parse(readFileSync(join(dir, 'slice.json'), 'utf8'));
    function compare(scale, title, shiftPage, shiftRaster, changeReturn = false) {
        const log = [{ event: 'opened', document: 'fixture', pages: 1 }];
        for (const [index, zoom] of [1, 1, 2.1, 1].entries()) {
            const s = zoom * scale;
            const [vx, vy, vw, vh] = [12, 34, 780, 340].map((n) => n * scale);
            const w = Math.floor(612 * s);
            const h = Math.floor(792 * s);
            const x = vx + Math.max(20 * scale, Math.round((vw - w) / 2)) + shiftPage * scale;
            const y = vy + (20 - 16) * scale;
            const matrix = [s, 0, 0, -s, 0, 792 * s + shiftRaster * scale];
            const width = Math.min(w, vx + vw - 14 * scale - x);
            const height = Math.min(h, vy + vh - y);
            const pixels = operation([join(dir, 'zoom.pdf')], {
                operation: 'renderPageTile',
                pages: [1],
                payload: { width, height, matrix, opaque: true, slice, revision: 'hosted' },
            });
            const canvas = createCanvas(820 * scale, 400 * scale + title);
            const context = canvas.getContext('2d');
            context.putImageData(new ImageData(Uint8ClampedArray.from(pixels), width, height), x, y + title);
            if (changeReturn && index === 3) {
                context.fillStyle = 'red';
                context.fillRect(x + 8, y + title + 8, 1, 1);
            }
            writeFileSync(join(dir, `zoom-${index}.png`), canvas.toBuffer('image/png'));
            log.push({
                event: 'rest',
                document: 'fixture',
                missing: 0,
                zoom,
                scaleFactor: scale,
                clientSize: [820, 400],
                viewportOrigin: [12, 34],
                viewport: [780, 340],
                scroll: [0, 16],
                pages: [{ page: 1, device: [x, y, w, h], matrix }],
            });
        }
        writeFileSync(join(dir, 'zoom.jsonl'), log.map((event) => JSON.stringify(event)).join('\n'));
        return spawnSync(process.execPath, [join(here, 'compare.mjs'), dir, dir, 'zoom'], { encoding: 'utf8' });
    }
    for (const [scale, title] of [
        [1, 0],
        [1.5, 36],
        [2, 54],
    ]) {
        const aligned = compare(scale, title, 0, 0);
        assert.equal(aligned.status, 0, aligned.stderr);
        assert.match(aligned.stdout, /"changed":0,"editedPixels":[1-9]/);
    }
    for (const [page, raster] of [
        [13, 0],
        [0, 11],
    ]) {
        const shifted = compare(1, 27, page, raster);
        assert.notEqual(shifted.status, 0, 'accepted a common placement error');
        assert.match(shifted.stderr, /source photo anchor/);
    }
    const changed = compare(1, 27, 0, 0, true);
    assert.notEqual(changed.status, 0, 'accepted a changed zoom-return pixel');
    assert.match(changed.stdout, /"changed":1,/);
});
