// The Swift driver captures only the viewer, without shadow, at backing scale.
// Anchor to the bottom of its content for replay. Check actual-size placement
// against the source photograph separately, without aligning the captures.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { operation } from './operation.mjs';

const [fixtures, out, lane] = process.argv.slice(2);
const log = readFileSync(join(out, lane + '.jsonl'), 'utf8')
    .trim()
    .split('\n')
    .map((line) => JSON.parse(line));
const opened = log.find((e) => e.event === 'opened');
const rests = log.filter((e) => e.event === 'rest');
const zoom = lane === 'zoom';
const file = join(fixtures, zoom ? 'zoom.pdf' : 'valid.pdf');
const edited = zoom ? JSON.parse(readFileSync(join(fixtures, 'slice.json'), 'utf8')) : { intent: 'display' };

function luma(data, i) {
    return data[i] * 0.2126 + data[i + 1] * 0.7152 + data[i + 2] * 0.0722;
}

function correlate(a, b) {
    let x = 0,
        y = 0,
        xx = 0,
        yy = 0,
        xy = 0;
    for (let i = 0; i < a.length; i += 4) {
        const p = luma(a, i);
        const q = luma(b, i);
        x += p;
        y += q;
        xx += p * p;
        yy += q * q;
        xy += p * q;
    }
    const count = a.length / 4;
    return (xy - (x * y) / count) / Math.sqrt((xx - (x * x) / count) * (yy - (y * y) / count));
}

function difference(a, b, tolerance) {
    assert.equal(a.length, b.length);
    let total = 0;
    for (let i = 0; i < a.length; i += 4) {
        if (Math.abs(a[i] - b[i]) > tolerance || Math.abs(a[i + 1] - b[i + 1]) > tolerance || Math.abs(a[i + 2] - b[i + 2]) > tolerance) {
            total += 1;
        }
    }
    return total;
}

async function frame(index) {
    const rest = rests[index];
    assert.equal(rest.missing, 0);
    assert.equal(rest.document, opened.document);
    const image = await loadImage(readFileSync(join(out, `${lane}-${index}.png`)));
    const context = createCanvas(image.width, image.height).getContext('2d');
    context.drawImage(image, 0, 0);
    const toDevice = (v) => Math.round(v * rest.scaleFactor);
    const [clientWidth, height] = rest.clientSize.map(toDevice);
    const [vx, vy] = rest.viewportOrigin.map(toDevice);
    const [vw, vh] = rest.viewport.map(toDevice);
    const title = image.height - height;
    assert.equal(image.width, clientWidth);
    assert.ok(vx >= 0 && vy >= 0 && vw > 0 && vh > 0 && vx + vw <= clientWidth && vy + vh <= height);
    assert.ok(title >= 0 && title <= 100 * rest.scaleFactor);
    if (zoom && (index === 1 || index === 3)) {
        // At the commanded 100%, a PDF point is one logical pixel. In zoom.pdf
        // the 612 x 792 page paints its photo at (50, 520), size 144 x 108.
        // Check its top and left edges in the window, without the replay's
        // page rectangle, matrix or engine pixels.
        const [sx, sy] = rest.scroll;
        const left = vx + toDevice(Math.max(20, (rest.viewport[0] - 612) / 2) - sx) + toDevice(50);
        const top = vy + toDevice(20 - sy) + toDevice(792 - 520 - 108);
        function pixel(x, y) {
            assert.ok(x >= vx && x < vx + vw && y >= vy && y < vy + vh, 'source photo anchor outside the viewport');
            return luma(context.getImageData(x, title + y, 1, 1).data, 0);
        }
        // Allow for edge antialiasing. Just outside is paper; just inside the
        // upper-left part of this photograph is dark.
        const dx = toDevice(20);
        const dy = toDevice(16);
        assert.ok(pixel(left - 2, top + dy) > 240 && pixel(left + 2, top + dy) < 190, 'source photo anchor: left edge');
        assert.ok(pixel(left + dx, top - 2) > 240 && pixel(left + dx, top + 2) < 190, 'source photo anchor: top edge');
    }
    const frames = [];
    for (const { page, device, matrix } of rest.pages) {
        const [x, y, w, h] = device;
        const left = Math.max(vx, x);
        const top = Math.max(vy, y);
        // The vertical overlay scrollbar (14 logical px at the viewport's right edge)
        // paints over pages wider than the viewport whenever content scrolls vertically.
        const scrollbar = (h > vh || opened.pages > 1) && vh > toDevice(24) ? toDevice(14) : 0;
        const width = Math.min(vx + vw - scrollbar, x + w) - left;
        const rows = Math.min(vy + vh, y + h) - top;
        if (width < 8 || rows < 8) {
            continue;
        }
        const actual = context.getImageData(left, top + title, width, rows).data;
        const transform = [...matrix];
        transform[4] -= left - x;
        transform[5] -= top - y;
        const render = (number, slice = edited) => {
            const pixels = operation([file], {
                operation: 'renderPageTile',
                pages: [number],
                payload: { width, height: rows, matrix: transform, opaque: true, slice, revision: 'hosted' },
            });
            assert.equal(pixels.length, actual.length);
            return pixels;
        };
        const reference = render(page);
        const score = correlate(actual, reference);
        const neighbours = [page - 1, page + 1].filter((n) => n >= 1 && n <= opened.pages).map((n) => correlate(actual, render(n)));
        const within2 = 1 - difference(actual, reference, 2) / (rows * width);
        console.log(JSON.stringify({ lane, index, page, zoom: rest.zoom, width, rows, score, neighbours, within2 }));
        assert.ok(
            score >= 0.75 && score - Math.max(-1, ...neighbours) >= 0.1 && within2 >= 0.99,
            'capture differs from the requested engine page',
        );
        frames.push({
            context,
            title,
            left: left - x,
            top: top - y,
            right: left - x + width,
            bottom: top - y + rows,
            device,
            render,
            actual,
            page,
        });
    }
    assert.ok(frames.length && frames.some((p) => p.page === 1));
    return frames[0];
}

if (zoom) {
    assert.equal(rests.length, 4);
    assert.deepEqual(
        rests.slice(1).map((r) => Math.round(r.zoom * 100)),
        [100, 210, 100],
    );
    await frame(0);
    const before = await frame(1);
    await frame(2);
    const after = await frame(3);
    assert.equal(before.page, after.page);
    assert.deepEqual(before.device.slice(2), after.device.slice(2));
    const left = Math.max(before.left, after.left);
    const top = Math.max(before.top, after.top);
    const width = Math.min(before.right, after.right) - left;
    const height = Math.min(before.bottom, after.bottom) - top;
    assert.ok(width > 0 && height > 0);
    const overlap = (f) => f.context.getImageData(left + f.device[0], top + f.device[1] + f.title, width, height).data;
    const changed = difference(overlap(before), overlap(after), 0);
    const editedPixels = difference(before.actual, before.render(before.page, { intent: 'display' }), 2);
    console.log(JSON.stringify({ overlap: width * height, changed, editedPixels }));
    assert.equal(changed, 0);
    assert.ok(editedPixels > 0);
} else {
    assert.equal(lane, 'control-pdf');
    await frame(0);
}
