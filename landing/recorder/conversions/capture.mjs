import { readFile, writeFile } from 'node:fs/promises';
import { PDFDocument } from 'pdf-lib';
import { execFileSync, spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { bounds, chooseFiles, createAppTranslator, launchChrome, openViewerPage } from '../guides/browser.mjs';

const dir = '.devkit/conversions/';
const source = await readFile('.devkit/extract-pages/Atlas.pdf');
const damaged = Buffer.from(source.toString('latin1').replace(/startxref\s+\d+\s+%%EOF/u, 'startxref\n9\n%%EOF'), 'latin1');
const broken = dir + 'Index.pdf';
await writeFile(broken, damaged);
const diagnostic = spawnSync('qpdf', ['--check', broken], { encoding: 'utf8' });
assert.equal(diagnostic.status, 3);
assert.match(diagnostic.stderr, /xref not found/);
const t = await createAppTranslator('en');
const browser = await launchChrome({ channel: process.env.CHROME_CHANNEL || 'chromium' });
const commands = process.argv.slice(2);
const openStart = () => openViewerPage(browser, { viewport: { width: 1320, height: 900 }, locale: 'en', dismissInstall: true });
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
            targets[key] = await bounds(el);
            console.log(key, targets[key]);
        }
    };
    const choose = (button, files) => chooseFiles(p, button, files);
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
                const combine = btn(t('dialogs.combineFiles'));
                await shot('combine', combine);
                await combine.click();
                const chooseButton = btn(t('combinePdf.chooseFiles'));
                await shot('choose', chooseButton);
                await choose(chooseButton, [dir + 'Coast.tif', dir + 'Ridge.png']);
                await p.locator('[data-combine-row]').last().waitFor();
                const merge = btn(t('combinePdf.combineCountAction', { count: 2 }));
                await shot('order', merge);
                await merge.click();
            } else {
                const open = btn(t('toolbar.openPdf'));
                await shot('open', open);
                await choose(open, task === 'djvu' ? dir + 'Coast.djvu' : broken);
            }
            if (task === 'djvu') {
                const cv = p.getByText(t('menu.convertToPdf'), { exact: true }).first();
                await cv.waitFor({ timeout: 30000 });
                await p.waitForTimeout(800);
                await shot('convert', cv);
                await cv.click();
                const convert = btn(t('common.convert'));
                await shot('dialog', convert);
                await convert.click();
            }
            await loaded();
            if (task === 'repair') {
                const menu = btn(t('toolbar.appMenu'));
                await shot('menu', menu);
                await menu.click();
                const option = p.getByText(t('menu.repairAndSave'), { exact: true }).first();
                await shot('files', option);
                await download(option);
            } else {
                const saveOptions = btn(t('toolbar.saveOptions'));
                await shot('save', saveOptions);
                await saveOptions.click();
                const save = p.getByText(t('toolbar.saveAs'), { exact: true }).first();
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
        const openAgain = btn(t('toolbar.openPdf'));
        await shot('again', openAgain);
        await choose(openAgain, path);
        await loaded();
        await shot('reopen');
        const advance = t(task === 'repair' ? 'pageDropdown.lastPage' : 'pageDropdown.nextPage');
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
