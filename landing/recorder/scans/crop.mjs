import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { launchChrome, touchDrag } from '../guides/browser.mjs';
import { button, fixture, hash, label, openScan, session, swipe } from './session.mjs';

async function draw(p, phone, box, snap) {
    const points = Array.from({ length: 25 }, (_, i) => [
        Math.round(box.x + box.width * (0.025 + (0.88 * i) / 24)),
        Math.round(box.y + box.height * (0.051 + (0.895 * i) / 24)),
    ]);
    if (phone) {
        await touchDrag(p, points, {
            pointOptions: { id: 1, radiusX: 4, radiusY: 4, force: 0.75 },
            onStep: async (i, pointer) => {
                await p.waitForTimeout(36);
                await snap('drag-' + i, null, { pointer });
            },
        });
        return;
    }
    for (let i = 0; i < points.length; i++) {
        const [x, y] = points[i];
        await p.mouse.move(x, y);
        if (!i) {
            await p.mouse.down();
        }
        await p.waitForTimeout(36);
        await snap('drag-' + i, null, { pointer: [x, y] });
    }
    await p.mouse.up();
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
    const { p, action, viewport, t } = await openScan(browser, mode, 'en');
    const snap = await session(p, dir);
    const more = button(p, t('toolbar.moreTools'));
    const canvas = p.locator('.page_container--rendered[data-page="1"] canvas').first();
    const copy = dir + '/cropped.pdf';
    try {
        await snap('reader', more);
        await action(more);
        await p.waitForTimeout(480);
        if (!phone) {
            const fit = label(p, t('zoom.fitHeight'));
            await snap('fit', fit);
            await action(fit);
            await p.waitForTimeout(1200);
            await snap('fitted', more);
            await action(more);
            await p.waitForTimeout(480);
        }
        const cropLabel = t('toolbar.crop');
        const crop = phone ? p.getByRole('menuitem', { name: cropLabel, exact: true }) : label(p, cropLabel);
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
        const current = label(p, t('print.scopeCurrent', { page: 1 }));
        if (phone) {
            await snap('scope');
            await swipe(p, (index, touch) => snap('scope-' + index, null, { touch }), 480, 210);
            assert((await current.boundingBox()).y < 520);
        }
        await snap('current', current);
        await action(current);
        const apply = button(p, t('crop.apply'));
        await snap('apply', apply);
        await action(apply);
        await p.waitForTimeout(1450);
        const options = phone ? more : button(p, t('toolbar.saveOptions'));
        await snap('cropped', options);
        await action(options);
        await p.waitForTimeout(570);

        const saveLabel = t('toolbar.saveAs');
        const save = phone ? p.getByRole('menuitem', { name: saveLabel, exact: true }) : label(p, saveLabel);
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
            await button(out, t('toolbar.moreTools')).click();
            await label(out, t('zoom.fitHeight')).click();
            await out.waitForTimeout(950);
        }
        const nextPage = button(out, t('pageDropdown.nextPage'));
        await check('first', phone ? null : nextPage);
        if (phone) {
            await swipe(out, (index, touch) => check('scroll-' + index, null, { touch }), 533, 420);
        } else {
            await nextPage.click();
        }
        await out.waitForTimeout(970);
        await check('next');
    } finally {
        await out.close();
    }
    await writeFile(dir + '/proof.json', JSON.stringify({ viewport, mode, locale: 'en', before, after, inputHash, copy }, null, 2));
}
const browser = await launchChrome();
try {
    for (const mode of process.argv.slice(2)) {
        await take(browser, mode);
    }
} finally {
    await browser.close();
}
