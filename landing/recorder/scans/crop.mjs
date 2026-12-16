import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { button, fixture, hash, label, openScan, session, swipe } from './session.mjs';

async function draw(p, phone, box, snap) {
    const c = phone ? await p.context().newCDPSession(p) : null;
    try {
        for (let i = 0; i <= 24; i++) {
            const x = Math.round(box.x + box.width * (0.025 + (0.88 * i) / 24));
            const y = Math.round(box.y + box.height * (0.051 + (0.895 * i) / 24));
            if (c) {
                await c.send('Input.dispatchTouchEvent', {
                    type: i ? 'touchMove' : 'touchStart',
                    touchPoints: [{ x, y, id: 1, radiusX: 4, radiusY: 4, force: 0.75 }],
                });
            } else {
                await p.mouse.move(x, y);
                if (!i) {
                    await p.mouse.down();
                }
            }
            await p.waitForTimeout(36);
            await snap('drag-' + i, null, { pointer: [x, y] });
        }
        if (c) {
            await c.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        } else {
            await p.mouse.up();
        }
    } finally {
        await c?.detach();
    }
}

function info(file) {
    const output = execFileSync('pdfinfo', ['-box', '-f', '1', '-l', '2', file], { encoding: 'utf8' });
    assert.match(output, /Pages:\s+4\b/);
    const boxes = [...output.matchAll(/^Page\s+([12])\s+(CropBox|MediaBox):\s+(.+)$/gm)];
    assert.equal(boxes.length, 4);
    return Object.fromEntries(boxes.map(([, page, key, val]) => [page + key, val.trim().split(/\s+/).map(Number)]));
}

async function take(browser, mode) {
    const phone = mode === 'phone';
    const dir = '.devkit/scans-v2/crop-pages/' + mode + '-en';
    const inputHash = await hash(fixture);
    const { p, action, viewport } = await openScan(browser, mode, 'en');
    const snap = await session(p, dir);
    const more = button(p, 'More tools');
    const canvas = p.locator('.page_container--rendered[data-page="1"] canvas').first();
    const copy = dir + '/cropped.pdf';
    try {
        await snap('reader', more);
        await action(more);
        await p.waitForTimeout(480);
        if (!phone) {
            const fit = label(p, 'Fit Height');
            await snap('fit', fit);
            await action(fit);
            await p.waitForTimeout(1200);
            await snap('fitted', more);
            await action(more);
            await p.waitForTimeout(480);
        }
        const crop = phone ? p.getByRole('menuitem', { name: 'Crop Pages', exact: true }) : label(p, 'Crop Pages');
        await snap('menu');
        if (phone) {
            for (let j = 0; j < 3 && (await crop.boundingBox()).y > viewport.height - 70; j++) {
                await swipe(p, (index, touch) => snap('swipe-' + j + '-' + index, null, { touch }));
                await snap('menu-' + j);
            }
        }
        await snap('tool', crop);
        await action(crop);
        await p.waitForTimeout(670);
        const bounds = await canvas.boundingBox();
        console.log('Page', bounds);
        assert(bounds.y + bounds.height < viewport.height);
        await snap('outline');
        await draw(p, phone, bounds, snap);
        await p.waitForTimeout(750);
        const current = label(p, 'Current page (1)');
        if (phone) {
            await snap('scope');
            await swipe(p, (index, touch) => snap('scope-' + index, null, { touch }), 480, 210);
            assert((await current.boundingBox()).y < 520);
        }
        await snap('current', current);
        await action(current);
        await snap('apply', button(p, 'Apply Crop'));
        await action(button(p, 'Apply Crop'));
        await p.waitForTimeout(1450);
        const options = phone ? more : button(p, 'Save options');
        await snap('cropped', options);
        await action(options);
        await p.waitForTimeout(570);

        const save = phone ? p.getByRole('menuitem', { name: 'Save As...', exact: true }) : label(p, 'Save As...');
        await snap('save', save);
        const download = p.waitForEvent('download');
        await action(save);
        await (await download).saveAs(copy);
    } catch (err) {
        await snap('error');
        throw err;
    } finally {
        await p.close();
    }
    const before = info(fixture),
        after = info(copy);
    console.log({ before, after });
    assert.deepEqual(before['1MediaBox'], after['1MediaBox']);
    assert.deepEqual(before['2CropBox'], after['2CropBox']);
    assert.deepEqual(before['2MediaBox'], after['2MediaBox']);
    for (let i = 0; i < 4; i++) {
        assert(i < 2 ? after['1CropBox'][i] > before['1CropBox'][i] : after['1CropBox'][i] < before['1CropBox'][i]);
    }
    assert.equal(await hash(fixture), inputHash);
    const { p: out } = await openScan(browser, mode, 'en', copy);
    try {
        const check = await session(out, dir + '/result');
        if (!phone) {
            await button(out, 'More tools').click();
            await label(out, 'Fit Height').click();
            await out.waitForTimeout(950);
        }
        await check('first', phone ? null : button(out, 'Next Page'));
        if (phone) {
            await swipe(out, (index, touch) => check('scroll-' + index, null, { touch }), 533, 420);
        } else {
            await button(out, 'Next Page').click();
        }
        await out.waitForTimeout(970);
        await check('next');
    } finally {
        await out.close();
    }
    await writeFile(dir + '/proof.json', JSON.stringify({ viewport, mode, locale: 'en', before, after, inputHash, copy }, null, 2));
}
const browser = await chromium.launch({ channel: process.env.CHROME_CHANNEL || 'chrome', executablePath: process.env.CHROME_EXECUTABLE });
try {
    for (const mode of process.argv.slice(2)) {
        await take(browser, mode);
    }
} finally {
    await browser.close();
}
