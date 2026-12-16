import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { fixture } from './atlas.mjs';
import { bounds, center, record } from '../reading/walkthrough.mjs';

const view = process.argv[2] || 'computer';
const lang = process.argv[3] || 'en';
assert(['computer', 'phone'].includes(view) && ['en', 'ru'].includes(lang));
await record('extract-pages', view, lang, async ({ page, dir, phone, more, sidebar, open, act, step, shot, target, wheel, swipe }) => {
    await open(fixture);
    const rail = (n) => page.locator('[data-thumbnail-page="' + n + '"]:visible').first();
    const check = (n) => rail(n).locator('.pdf-thumbnail-selection-toggle');
    const thumb = (n) => rail(n).locator('img,canvas').first();
    // The full row includes the page number below the PDF image.
    const rowDetail = async (n) => {
        const [, top] = await bounds(rail(n));
        const [, y, , height] = await bounds(rail(n).locator('[data-document-thumbnail-label]'));
        if (phone) {
            assert(
                top >= 116 && y + height <= 630,
                'Thumbnail overlaps the header or selection bar: ' + n + ', ' + top + '…' + (y + height),
            );
        }
        return [0, top, phone ? 390 : 272, y + height - top];
    };
    const count = page.locator('.page-selection-bar-label:visible').first();
    const showPages = async () => {
        if (phone) {
            await target(more, 2.4, [242, 0, 148, 56]);
            await act(more);
            await sidebar.waitFor();
            await shot(1);
            const [, top] = await bounds(sidebar);
            await target(sidebar, 2.6, [0, top - 48, 390, 106]);
        } else {
            await target(sidebar, 2, [0, 0, 272, 96]);
        }
        await act(sidebar);
    };
    step('sidebar');
    await shot(1.6);
    await showPages();
    await thumb(2).waitFor();
    await shot(phone ? 1 : 1.4, { detail: phone ? [0, 0, 390, 112] : [0, 64, 273, 112] }, 600);
    if (phone) {
        // Make room for the selection bar before showing the third thumbnail.
        await swipe(122, 560, 234, 7);
    } else {
        step('checkbox');
        const box = await bounds(thumb(2));
        const pointer = center(box);
        await page.mouse.move(...pointer);
        const detail = await rowDetail(2);
        await shot(1.4, { pointer, click: false, detail });
        const focus = await bounds(check(2));
        await shot(3.6, { focus, pointer, from: pointer, click: false, detail });
    }
    step('select-pages');
    const select = async (n) => {
        await thumb(n).waitFor();
        const detail = await rowDetail(n);
        await target(check(n), 1.8, detail);
        await act(check(n));
        const focus = await bounds(check(n));
        if (!phone) {
            await page.mouse.move(focus[0] + 65, focus[1] + 29);
        }
        await shot(1.1, { detail });
    };
    await select(2);
    await select(3);
    if (phone) {
        await swipe(122, 606, 493, 13);
    } else {
        await wheel(148, 485, 425);
    }
    await select(5);
    const countBox = await bounds(count);
    const actions = phone ? [0, countBox[1] - 9, 390, 89] : [0, countBox[1] - 12, 274, 75];
    const label = await count.innerText();
    assert.match(label, /3/);
    await shot(1.3, { detail: actions });
    step('extract');
    const extract = page
        .locator('.page-selection-bar-actions:visible')
        .getByRole('button', { name: lang === 'ru' ? 'Извлечь в новый PDF' : 'Extract to New PDF', exact: true });
    const focus = await bounds(extract);
    const area = phone ? actions : [0, focus[1] - 15, 274, 83];
    if (!phone) {
        await extract.hover();
    }
    await shot(2.3, { focus, detail: area, click: false }, 750);
    await shot(2.4, { focus, detail: area });
    const event = page.waitForEvent('download');
    await act(extract);
    const download = await event;
    const path = dir + '/output.pdf';
    await download.saveAs(path);
    const numbers = (file) => execFileSync('pdftotext', [file, '-'], { encoding: 'utf8' }).replace(/\D/g, '');
    assert.equal(numbers(path), '235');
    assert.equal(numbers(fixture), '123456');
    console.log('Verified', path, download.suggestedFilename(), numbers(path), fixture, numbers(fixture), label, focus);
    await page.getByText(download.suggestedFilename(), { exact: true }).first().waitFor({ state: 'attached' });
    if (phone) {
        await page.locator('.editor-pane.is-active .page_container[data-page="1"][data-page-visual="ready"]:visible').first().waitFor();
    }
    await shot(1.3, {}, 800);
    step('check-copy');
    await showPages();
    await thumb(3).waitFor();
    if (phone) {
        await shot(3, {}, 750);
        await swipe(122, 560, 118, 5);
        await shot(2.5);
    } else {
        await shot(4, { detail: [332, 0, 269, 85] }, 750);
        step('check-original');
        const tab = page
            .locator('.tab-label:visible')
            .filter({ hasText: /^Atlas\.pdf$/ })
            .first();
        await target(tab, 2, [0, 0, 265, 105]);
        await tab.click();
        await thumb(1).waitFor({ state: 'attached' });
        await shot(3.5, { detail: [332, 0, 269, 85] }, 700);
    }
});
