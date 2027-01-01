import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { writeFile } from 'node:fs/promises';
import { launchChrome } from '../guides/browser.mjs';
import { button, filmScale, fixture, hash, label, openScan, session } from './session.mjs';

const folder = (slug) => '.devkit/scans-v2/' + slug + '/computer-en';
const dir = folder('searchable-pdf');
const dest = folder('review-to-docx');
const result = dir + '/searchable.pdf';
const mode = 'computer',
    locale = 'en';
async function command(p, t, snap, name) {
    const more = button(p, t('toolbar.moreTools'));
    await snap('reader', more);
    await more.click();
    await p.waitForTimeout(480);
    const item = label(p, name);
    await snap('command', item);
    await item.click();
    await p.waitForTimeout(720);
}
async function recognize(browser) {
    const inputHash = await hash(fixture);
    const { p, t } = await openScan(browser, mode, locale);
    const snap = await session(p, dir);
    try {
        await command(p, t, snap, t('toolbar.recognizeText'));
        const dialog = p.getByRole('dialog').first();
        const pages = label(dialog, t('ocr.allPages', { count: 4 }));
        await snap('pages', pages);
        await pages.click();
        const search = dialog.getByPlaceholder(t('ocr.languagePicker.searchPlaceholder'));
        await snap('search', search);
        await search.fill('deu');
        await p.waitForTimeout(450);
        for (const [key, code] of [
            ['German', 'deu'],
            ['English', 'eng'],
        ]) {
            if (code === 'eng') {
                await snap('filter', search);
                await search.clear();
                await p.waitForTimeout(430);
            }
            const row = label(dialog, t(`ocr.languagePicker.names.${code}`));
            const { y } = await row.boundingBox();
            assert(y > 220 && y < 620, 'Language out of view');
            await snap(key, row);
            await row.click();
            await p.waitForTimeout(360);
        }
        const start = button(dialog, t('ocr.languagePicker.downloadAndStart'));
        await snap('start', start);
        await start.click();
        const activity = p.locator('.document-activity-row[data-activity-kind="ocr"]').first();
        await activity.waitFor();
        await p.waitForFunction(
            () => {
                const row = document.querySelector('.document-activity-row[data-activity-kind="ocr"]');
                return row && !/Downloading|Preparing/i.test(row.innerText) && /[1-3]\s*\/\s*4/.test(row.innerText);
            },
            null,
            { timeout: 110000 },
        );
        console.log('Printed status', await activity.innerText());
        await snap('running');
        await p.waitForFunction(
            () => !document.querySelector('.document-activity-row[data-activity-kind="ocr"]') && document.body.innerText.includes('Edessa'),
            null,
            { timeout: 180000 },
        );
        await p.waitForTimeout(1080);
        const save = button(p, t('toolbar.save'));
        await save.hover();
        await p.waitForTimeout(1750);
        await snap('save', save);
        const dl = p.waitForEvent('download');
        await save.click();
        await (await dl).saveAs(result);
        const first = execFileSync('pdftotext', ['-f', '1', '-l', '1', result, '-'], { encoding: 'utf8' });
        assert.equal(first.match(/Edessa/g)?.length, 2);
        assert.equal(inputHash, await hash(fixture));
    } catch (e) {
        await snap('error');
        throw e;
    } finally {
        await p.close();
    }
}
async function find(browser) {
    const { p, viewport, t } = await openScan(browser, mode, locale, result);
    const snap = await session(p, dir + '/reopened');
    try {
        await snap('pdf');
        await p.keyboard.press('Control+f');
        const field = p.getByPlaceholder(t('search.placeholder'));
        await field.waitFor();
        await p.waitForTimeout(550);
        await snap('find', field);
        await field.pressSequentially('Edessa', { delay: 105 });
        await p.keyboard.press('Enter');
        const hits = p.locator('button.document-search-result');
        await hits.first().waitFor();
        await p.waitForTimeout(1150);
        const n = await hits.count();
        assert.equal(n, 2);
        console.log('Search results', n, await hits.allTextContents());
        await snap('result', hits.first());
        await hits.first().click();
        await p.waitForTimeout(980);
        await snap('highlight');
        await writeFile(
            dir + '/proof.json',
            JSON.stringify({ viewport, mode, locale, result, hits: n, hash: await hash(result) }, null, 2),
        );
    } catch (e) {
        await snap('error');
        throw e;
    } finally {
        await p.close();
    }
}
async function review(browser) {
    const { p, viewport, t } = await openScan(browser, mode, locale, result);
    const snap = await session(p, dest);
    try {
        await command(p, t, snap, t('textReview.title'));
        const line = p.locator('textarea').nth(3);
        await line.waitFor();
        const text = await line.inputValue();
        console.log('Source line', text);
        assert(text.includes(') acobitische'));
        await snap('open');
        await p.mouse.move(805, 519);
        for (let i = 0; i < 8; i++) {
            await p.mouse.wheel(0, 39);
            await p.waitForTimeout(125);
            await snap('scroll-' + i);
        }
        const box = await line.boundingBox();
        assert(box.y > 218 && box.y + box.height < 720);
        await snap('draft', line);
        await line.click();
        const offset = text.indexOf(') acobitische');
        await line.evaluate((area, i) => area.setSelectionRange(i, i + 2), offset);
        await snap('selected', line);
        await p.keyboard.type('j');
        assert.equal(await line.inputValue(), text.replace(') acobitische', 'jacobitische'));
        await p.waitForTimeout(650);
        await snap('fixed', line);
        const exportLabel = t('toolbar.exportDocx');
        const exp = button(p, exportLabel);
        await snap('export', exp);
        await exp.click();
        await p.waitForTimeout(540);
        const dialog = p.getByRole('dialog').first();
        const page = label(dialog, t('print.scopeCurrent', { page: 1 }));
        await snap('page', page);
        await page.click();
        const confirm = button(dialog, exportLabel);
        await snap('confirm', confirm);
        const dl = p.waitForEvent('download');
        await confirm.click();
        const doc = dest + '/corrected.docx';
        await (await dl).saveAs(doc);
        const xml = execFileSync('unzip', ['-p', doc, 'word/document.xml'], { encoding: 'utf8' });
        assert(xml.replace(/<[^>]+>/g, '').includes('einen, jacobitische'));
        await p.waitForTimeout(650);
        await snap('saved');
        await writeFile(dest + '/proof.json', JSON.stringify({ viewport, mode, locale, doc, hash: await hash(doc) }, null, 2));
    } catch (e) {
        await snap('error');
        throw e;
    } finally {
        await p.close();
    }
}
async function preview(browser) {
    const doc = dest + '/corrected.docx';
    const file = dest + '/corrected.html';
    const profile = pathToFileURL(resolve(dest, 'lo-profile'));
    execFileSync('soffice', ['-env:UserInstallation=' + profile, '--headless', '--convert-to', 'html', '--outdir', dest, doc]);
    const p = await browser.newPage({ viewport: { width: 1056, height: 762 }, deviceScaleFactor: filmScale });
    try {
        await p.goto(pathToFileURL(resolve(file)).href);
        await p.evaluate(() => document.fonts.ready);
        const range = await p.evaluate(() => {
            const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
            for (let n = walk.nextNode(); n; n = walk.nextNode()) {
                if (!n.nodeValue.includes('einen, jacobitische')) {
                    continue;
                }
                const i = n.nodeValue.indexOf('jacobitische');
                if (i < 0) {
                    continue;
                }
                const r = document.createRange();
                r.setStart(n, i);
                r.setEnd(n, i + 12);
                const { x, y, width, height } = r.getBoundingClientRect();
                return [x, y, width, height].map(Math.round);
            }
            return null;
        });
        assert(range && range[1] < 720);
        const snap = await session(p, dest + '/preview');
        await snap('docx', null, { focus: range });
    } finally {
        await p.close();
    }
}
const browser = await launchChrome();
try {
    for (const task of process.argv.slice(2)) {
        await { recognize, find, review, preview }[task](browser);
    }
} finally {
    await browser.close();
}
