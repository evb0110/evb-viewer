import { readFile, writeFile } from 'node:fs/promises';
import assert from 'node:assert/strict';
import { PDFDocument, PDFName, StandardFonts, rgb } from 'pdf-lib';
import { cutterPrints } from '../guides/harbor.mjs';
import { bounds, record } from './walkthrough.mjs';

async function sample(dir, mixed, phone = false) {
    const name = mixed ? 'Tides' : 'Coast';
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.HelveticaBold);
    const print = phone ? await cutterPrints(pdf) : undefined;
    for (let i = 0; i < 6; i++) {
        const p = pdf.addPage([600, 330]);
        const back = [rgb(0.046, 0.26, 0.33), rgb(0.67, 0.22, 0.074), rgb(0, 0.43, 0.43)][i % 3];
        const paper = rgb(1, 0.95, 0.83);
        p.drawRectangle({ x: 0, y: 0, width: 600, height: 330, color: back });
        p.drawCircle({ x: 410 + i * 16, y: 196 + i * 6, size: 70, color: rgb(1, 0.74, 0.32) });
        for (let j = 0; j < 3; j++) {
            let d = 'M 0 0 ';
            for (let x = 0; x <= 600; x += 5) {
                d += 'L ' + x + ' ' + (-100 - 32 * Math.sin(i + j + x / 65) + j * 30) + ' ';
            }
            p.drawSvgPath(d + 'L 600 0 Z', { color: paper, opacity: 0.33 });
        }
        p.drawText(String(i + 1).padStart(2, '0'), { x: 30, y: 145, size: 119, color: paper, font });
        p.drawText(i % 2 ? 'BAY' : 'BAYVIEW', { x: 37, y: 280, size: 23, color: paper, font });
        print?.(p, i);
        if (mixed && i % 2) {
            p.scale(0.5, 0.5);
        }
    }
    const fixture = dir + '/' + name + '.pdf';
    await writeFile(fixture, await pdf.save());
    return fixture;
}
async function layout({ page, dir, phone, t, button, act, open, shot, target, step, swipe }, mixed) {
    await open(await sample(dir, mixed, phone));
    const rects = () =>
        page.locator('.page_container[data-page]:visible').evaluateAll((els) =>
            els.slice(0, 4).map((el) => {
                const { x, y, width, height } = el.getBoundingClientRect();
                return [x, y, width, height].map(Math.round);
            }),
        );
    if (mixed && !phone) {
        await page.mouse.move(525, 458);
        await page.mouse.wheel(0, 320);
        await page.waitForTimeout(520);
    }
    const before = await rects();
    const zoom = phone ? button(t('toolbar.moreTools')) : page.locator('.zoom-controls-display:visible').first();
    const label = t(mixed ? 'zoom.equalizePageWidths' : 'zoom.facingWithFirstSingle');
    const control = phone ? page.getByRole(mixed ? 'menuitemcheckbox' : 'menuitemradio', { name: label, exact: true }) : button(label);
    const menu = async () => {
        await target(zoom, 2.8, phone ? [242, 0, 148, 56] : [566, 0, 265, 76]);
        await act(zoom);
        await shot(1.3);
        if (phone) {
            const view = page.getByRole('menuitem', { name: t('menu.view'), exact: true });
            await view.waitFor();
            for (let i = 0; (await bounds(view))[1] > 788; i++) {
                assert(i < 4);
                await swipe(248, 690, 400);
            }
            const [, y] = await bounds(view);
            await target(view, 2.7, [0, y - 56, 390, 112]);
            await act(view);
            await control.waitFor();
            await shot(1);
            for (let i = 0; (await bounds(control))[1] > 788; i++) {
                assert(i < 4);
                await swipe(220, 680, 345);
            }
        }
    };
    const choose = async () => {
        const [x, y, w] = await bounds(control);
        const area = phone ? [0, y - 56, 390, 168] : mixed ? [x - 8, y - 38, w + 16, 118] : [535, y - 39, 326, 92];
        await target(control, 3.2, area);
        await act(control);
        if (!phone) {
            await page.mouse.move(480, 338);
            await page.waitForTimeout(320);
            if (await page.locator('.zoom-dropdown:visible').count()) {
                await page.keyboard.press('Escape');
            }
        }
        await shot(1.5, {}, 780);
    };
    step(phone ? 'more-tools' : 'zoom');
    await shot(2);
    await menu();
    step(mixed ? 'equalize' : 'facing');
    await choose();
    const after = await rects();
    console.log('Layout check', before, after);
    if (mixed) {
        assert(before[0][2] > before[1][2] * 1.9 && after[0][2] === after[1][2]);
        step('compare');
        // The viewer preserves the reading position when the narrow pages
        // grow. Pan back to the top to compare the same page edges.
        if (phone && after[0][1] < before[0][1]) {
            await swipe(239, 310, after[0][1] - before[0][1] - 35, 6);
            assert.equal((await rects())[0][1], before[0][1]);
        }
        await shot(4);
        step('restore');
        await menu();
        await choose();
        await shot(3);
        const restored = await rects();
        console.log('Restored', restored);
        assert.equal(restored[1][2], before[1][2]);
    } else {
        assert(after[1][1] === after[2][1] && after[0][1] < after[1][1]);
        step('check-spread');
        await shot(4);
        await shot(2);
    }
}
async function split({ page, dir, t, open, shot, target, step, wheel }) {
    await open(await sample(dir, false));
    step('split-right');
    await shot(1.8);
    const tab = page.locator('.tab-label').first();
    await target(tab, 2.1, [0, 0, 265, 110]);
    await tab.click({ button: 'right' });
    const item = page.getByRole('menuitem', { name: t('menu.splitEditorRight'), exact: true });
    await target(item, 3.2);
    await item.click();
    const offsets = () =>
        page.locator('.page_container[data-page="1"]').evaluateAll((els) => els.map((el) => el.getBoundingClientRect().y));
    await shot(1.8, {}, 900);
    step('compare');
    const before = await offsets();
    await shot(2, { pointer: [805, 310], from: [325, 300], click: false });
    await wheel(805, 310, 574, 16);
    await shot(3.4, { pointer: [805, 310], from: [805, 310], click: false }, 850);
    const after = await offsets();
    console.log('Split offsets', before, after);
    assert.equal(after.length, 2);
    assert.equal(before[0], after[0]);
    assert(before[1] - after[1] > 320);
    step('close-pane');
    const close = page.locator('.tab-close').last();
    await target(close, 3, [521, 0, 267, 95]);
    await close.click();
    await shot(3.2, {}, 720);
    assert.equal((await offsets()).length, 1);
}
async function sidebarTab(ctx, name) {
    const { page, sidebar, target, shot } = ctx;
    const tab = page.getByRole('tab', { name, exact: true }).first();
    if (!(await tab.isVisible())) {
        await target(sidebar, 2, [0, 0, 265, 92]);
        await sidebar.click();
        await shot(0.7, {}, 580);
    }
    await target(tab, 2.2, [0, 62, 272, 113]);
    await tab.click();
    await shot(1, { detail: [0, 86, 272, 128] }, 450);
}
async function type(ctx, field, word, area) {
    const { page, shot } = ctx;
    await field.press('ControlOrMeta+a');
    for (const letter of word) {
        await page.keyboard.type(letter);
        await shot(0.15, { detail: area }, 50);
    }
    await shot(1.4, { detail: area });
    await page.keyboard.press('Enter');
}
async function search(ctx) {
    const { page, dir, t, button, open, shot, target, step } = ctx;
    await open(await sample(dir, false));
    step('search');
    await shot(1.5);
    await sidebarTab(ctx, t('sidebar.search'));
    step('query');
    const input = page.getByRole('textbox').first();
    await target(input, 1.6, [0, 89, 272, 132]);
    await input.click();
    await type(ctx, input, 'BAY', [0, 123, 272, 107]);
    await button('Match 1 01 BAYVIEW').waitFor();
    const matches = () => page.getByRole('button', { name: /^Match 1 / }).count();
    assert.equal(await matches(), 6);
    await shot(2.2, { detail: [0, 211, 272, 127] }, 560);
    step('whole-word');
    const whole = button(t('search.wholeWord'));
    await target(whole, 2.9, [0, 127, 272, 128]);
    await whole.click();
    const runSearch = button(t('search.runSearch'));
    await target(runSearch, 2.5, [0, 127, 272, 128]);
    await runSearch.click();
    await button('Match 1 01 BAYVIEW').waitFor({ state: 'hidden' });
    await shot(2.3, { detail: [0, 211, 272, 127] }, 660);
    assert.equal(await matches(), 3);
    step('jump');
    const hit = button('Match 1 02 BAY');
    await target(hit, 2.7);
    await hit.click();
    await shot(3.8, { detail: [307, 373, 246, 102] }, 650);
    console.log('Exact', await matches(), await page.locator('.page-controls-display').first().innerText());
}
async function jump(ctx, n) {
    const { page, target, shot } = ctx;
    const current = page.locator('.page-controls-display:visible').first();
    await target(current, 2.1, [337, 0, 251, 81]);
    await current.click();
    const input = page.locator('.page-controls-inline-input');
    await input.fill(String(n));
    await shot(1.6, { detail: [337, 0, 251, 81] });
    await page.keyboard.press('Enter');
    await shot(2, { detail: [337, 0, 251, 81] }, 750);
    assert((await current.innerText()).startsWith(String(n)));
}
async function bookmarks(ctx) {
    const { page, dir, t, button, open, shot, target, step } = ctx;
    await open(await sample(dir, false));
    step('choose-page');
    await shot(1.7);
    await jump(ctx, 2);
    step('bookmarks');
    await sidebarTab(ctx, t('sidebar.bookmarks'));
    step('add-bookmark');
    const edit = button(t('bookmarks.enterEditMode'));
    await target(edit, 2.2, [0, 87, 272, 129]);
    await edit.click();
    const add = button(t('bookmarks.addTopLevel'));
    await target(add, 2.2, [0, 87, 272, 129]);
    await add.click();
    const input = page.getByRole('textbox').first();
    await input.waitFor();
    await shot(1, { detail: [0, 113, 272, 125] });
    await type(ctx, input, 'Lagoon', [0, 113, 272, 125]);
    await shot(1, { detail: [0, 113, 272, 125] });
    step('save');
    const leave = button(t('bookmarks.exitEditMode'));
    await target(leave, 2.2, [0, 96, 272, 134]);
    await leave.click();
    const saveButton = button(t('toolbar.save'));
    await target(saveButton, 2.5, [0, 0, 268, 102]);
    const event = page.waitForEvent('download');
    await saveButton.click();
    const download = await event;
    const result = dir + '/saved/' + download.suggestedFilename();
    await download.saveAs(result);
    const saved = await PDFDocument.load(await readFile(result));
    const bookmark = saved.catalog.lookup(PDFName.of('Outlines')).lookup(PDFName.of('First'));
    assert.equal(bookmark.lookup(PDFName.of('Title')).decodeText(), 'Lagoon');
    assert.equal(bookmark.lookup(PDFName.of('Dest')).get(0), saved.getPage(1).ref);
    console.log('Saved', result, 'Lagoon 2');
    await shot(1.5, {}, 680);
    step('reopen');
    const close = button(t('tabs.closeTab'));
    await target(close, 1.8, [0, 0, 268, 104]);
    await close.click();
    await target(button(t('toolbar.openPdf')), 2.2);
    await open(result);
    await shot(1.3);
    await sidebarTab(ctx, t('sidebar.bookmarks'));
    step('jump');
    const lagoon = button('Lagoon');
    await target(lagoon, 2.6, [0, 112, 272, 134]);
    await lagoon.click();
    await shot(3.6, { detail: [337, 0, 251, 81] }, 780);
    const number = await page.locator('.page-controls-display').first().innerText();
    assert(number.startsWith('2'));
    console.log('Reopened', number);
}
async function resume(ctx) {
    const { page, dir, t, button, open, shot, target, step, detail } = ctx;
    const dismiss = button(t('webApp.dismissInstallDesktop'));
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
    step('settings');
    await shot(1.8);
    const settings = page.locator('.rail-item', { hasText: t('toolbar.settings') });
    await target(settings, 2.3, detail(await bounds(settings), 268, 80));
    await settings.click();
    const remember = page.getByRole('switch', { name: t('settings.rememberDocumentView') });
    await remember.waitFor();
    console.log('Setting position', await bounds(remember));
    await shot(1.6);
    const box = await bounds(remember);
    const area = [box[0] - 10, Math.max(0, box[1] - 33), 289, 89];
    assert.equal(await remember.getAttribute('aria-checked'), 'false');
    await target(remember, 2.6, area);
    await remember.click();
    await shot(1.6, { detail: area });
    assert.equal(await remember.getAttribute('aria-checked'), 'true');
    step('open');
    const recent = page.locator('.rail-item', { hasText: t('emptyState.recentFiles') });
    await target(recent, 2.5, detail(await bounds(recent), 268, 80));
    await recent.click();
    await target(button(t('toolbar.openPdf')), 2.5);
    await open(await sample(dir, false));
    await shot(1.6);
    step('jump');
    await jump(ctx, 4);
    const close = button(t('tabs.closeTab'));
    await target(close, 2.2, [0, 0, 268, 108]);
    await close.click();
    const file = page.locator('[data-recent-open-actionable="true"] .recent-open').filter({ hasText: 'Coast.pdf' });
    await file.waitFor();
    await shot(1.3);
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    await file.waitFor();
    step('reopen');
    const [x, y] = await bounds(file);
    await target(file, 3.1, [x - 9, y - 16, 276, 92], { focus: [x, y, 168, 36] });
    await file.click();
    await button('4 / 6').waitFor();
    await shot(4, { detail: [337, 0, 251, 81] }, 880);
    const indicator = await page.locator('.page-controls-display').first().innerText();
    assert(indicator.startsWith('4'));
    console.log('Reopened Coast.pdf after reload', indicator);
}
const slug = process.argv[2],
    view = process.argv[3] || 'computer';
const scenarios = { 'split-view': split, 'find-text': search, 'resume-reading': resume, bookmarks };
const layoutGuide = slug === 'equalize-widths' || slug === 'facing-pages';
assert(view === 'computer' || view === 'phone');
assert(layoutGuide || (view === 'computer' && Object.hasOwn(scenarios, slug)));
await record(slug, view, 'en', async (ctx) => {
    if (layoutGuide) {
        return layout(ctx, slug === 'equalize-widths');
    }
    await scenarios[slug](ctx);
});
