import { chromium } from 'playwright';
import { readFile, writeFile } from 'node:fs/promises';
import { PDFDocument } from 'pdf-lib';
import { execFileSync, spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';

const dir = '.devkit/conversions/';
const source = await readFile('.devkit/extract-pages/Atlas.pdf');
const damaged = Buffer.from(source.toString('latin1').replace(/startxref\s+\d+\s+%%EOF/u, 'startxref\n9\n%%EOF'), 'latin1');
const broken = dir + 'Index.pdf';
await writeFile(broken, damaged);
const diagnostic = spawnSync('qpdf', ['--check', broken], { encoding: 'utf8' });
assert.equal(diagnostic.status, 3);
assert.match(diagnostic.stderr, /xref not found/);
const browser = await chromium.launch({ channel: 'chromium' });
const commands = process.argv.slice(2);
const opts = { viewport: { width: 1320, height: 900 }, deviceScaleFactor: 1.5, colorScheme: 'light', locale: 'en' };
async function openStart() {
    const page = await browser.newPage(opts);
    page.setDefaultTimeout(15000);
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded', timeout: 45000 });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true, null, { timeout: 30000 });
    const close = page.getByRole('button', { name: /^Dismiss install/ });
    if (await close.isVisible()) {
        await close.click();
    }
    return page;
}
async function capture(task, expected) {
    let p = await openStart();
    const path = dir + task + '.pdf';
    const btn = (name) => p.getByRole('button', { name, exact: true }).first();
    const targets = {};
    const shot = async (key, el) => {
        if (el) {
            await el.hover();
        }
        await p.waitForTimeout(550);
        await p.screenshot({ path: dir + task + '-' + key + '.png' });
        if (el) {
            const { x, y, width, height } = await el.boundingBox();
            targets[key] = [x, y, width, height].map(Math.round);
            console.log(key, targets[key]);
        }
    };
    const choose = async (button, files) => {
        const pending = p.waitForEvent('filechooser');
        await button.click();
        await (await pending).setFiles(files);
    };
    const loaded = () => p.locator('.page_container canvas').first().waitFor({ timeout: 35000 });
    const download = async (el) => {
        const event = p.waitForEvent('download', { timeout: 30000 });
        await el.click();
        await (await event).saveAs(path);
    };
    try {
        if (!process.env.RECHECK) {
            await shot('start');
            if (task === 'images') {
                await shot('combine', btn('Combine Files'));
                await btn('Combine Files').click();
                await shot('choose', btn('Choose Files'));
                await choose(btn('Choose Files'), [dir + 'Coast.tif', dir + 'Ridge.png']);
                await p.locator('[data-combine-row]').last().waitFor();
                await shot('order', btn('Combine 2 files'));
                await btn('Combine 2 files').click();
            } else {
                await shot('open', btn('Open File'));
                await choose(btn('Open File'), task === 'djvu' ? dir + 'Coast.djvu' : broken);
            }
            if (task === 'djvu') {
                const cv = p.getByText(/^Convert to PDF/).first();
                await cv.waitFor({ timeout: 30000 });
                await p.waitForTimeout(800);
                await shot('convert', cv);
                await cv.click();
                await shot('dialog', btn('Convert'));
                await btn('Convert').click();
            }
            await loaded();
            if (task === 'repair') {
                await shot('menu', btn('Menu'));
                await btn('Menu').click();
                const option = p.getByText('Repair PDF and Save', { exact: true }).first();
                await shot('files', option);
                await download(option);
            } else {
                await shot('save', btn('Save options'));
                await btn('Save options').click();
                const save = p.getByText(/^Save As/).first();
                await shot('saveas', save);
                await download(save);
            }
            await p.close();
            p = await openStart();
        }
        const output = await readFile(path);
        assert.equal((await PDFDocument.load(output)).getPageCount(), expected);
        execFileSync('qpdf', ['--check', path]);
        if (task === 'repair') {
            assert.notDeepEqual(output, damaged);
            assert.deepEqual(await readFile(broken), damaged);
            assert.equal(execFileSync('pdftotext', [path, '-'], { encoding: 'utf8' }).replace(/[^0-9]/g, ''), '123456');
        }
        execFileSync('pdftoppm', ['-scale-to', '600', path, dir + task]);
        await shot('again', btn('Open File'));
        await choose(btn('Open File'), path);
        await loaded();
        await shot('reopen');
        const advance = task === 'repair' ? 'Last Page' : 'Next Page';
        for (let n = task === 'repair' ? expected : 2; n <= expected; n++) {
            const control = btn(advance);
            await shot('to' + n, control);
            await control.click();
            await p
                .locator('.page_container[data-page="' + n + '"] canvas')
                .first()
                .waitFor();
            await p.mouse.move(0, 440);
            await p.waitForTimeout(750);
            await shot('page' + n);
        }
        await writeFile(dir + task + '-targets.json', JSON.stringify(targets, null, 2));
        console.log('PASS', task, expected);
    } finally {
        await p.close();
    }
}
try {
    for (const [task, count] of Object.entries({ images: 3, djvu: 2, repair: 6 })) {
        if (!commands.length || commands.includes(task)) {
            await capture(task, count);
        }
    }
} finally {
    await browser.close();
}
