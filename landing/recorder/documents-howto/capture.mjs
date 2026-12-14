import { execFileSync } from 'node:child_process';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { PDFDocument, PDFName, degrees } from 'pdf-lib';
import { chromium } from 'playwright';
import { fixture } from '../extract-pages/atlas.mjs';

const [, , task, mode] = process.argv;
const touch = mode === 'touch';
const tasks = ['organize-pages', 'insert-pages', 'annotate-pdf', 'export-pages', 'number-pages', 'combine-pdfs'];
if (!tasks.includes(task) || (touch && !['combine-pdfs', 'export-pages'].includes(task))) {
    throw new Error('Choose a lesson slug, with optional touch only for combine-pdfs or export-pages.');
}
const shots = '.devkit/films/' + task + (touch ? '-touch' : '') + '/';
await mkdir(shots, { recursive: true });
const pdf = await PDFDocument.load(await readFile(fixture));
async function subset(name, idx, turn = false) {
    const part = await PDFDocument.create();
    const pages = await part.copyPages(pdf, idx);
    for (const p of pages) {
        part.addPage(p);
    }
    if (turn) {
        pages[2].setRotation(degrees(270));
    }
    const dest = shots + name + '.pdf';
    await writeFile(dest, await part.save());
    return dest;
}
const browser = await chromium.launch();
const page = await browser.newPage({
    viewport: touch ? { width: 390, height: 844 } : { width: 1120, height: 900 },
    deviceScaleFactor: 1.5,
    isMobile: touch,
    hasTouch: touch,
    colorScheme: 'light',
    locale: 'en',
});
page.setDefaultTimeout(5500);
const btn = (name) => page.getByRole('button', { name, exact: true }).first();
const log = async () =>
    console.log(
        (
            await page
                .locator('button:visible, [role=menuitem]:visible, [role=tab]:visible,textarea:visible')
                .evaluateAll((nodes) =>
                    nodes.map((n) =>
                        [
                            n.getAttribute('aria-label') || n.title || n.innerText.trim(),
                            Math.round(n.getBoundingClientRect().x),
                            Math.round(n.getBoundingClientRect().y),
                        ].join(' '),
                    ),
                )
        ).join(' | '),
    );
const targets = {};
const shot = async (name, target, delay = 320) => {
    if (target && target.hover && !touch) {
        await target.hover();
    }
    // Hold hover for tooltip frames and let the visible camera target settle.
    await page.waitForTimeout(delay);
    if (target?.boundingBox) {
        const { x, y, width, height } = await target.boundingBox();
        targets[name] = [Math.round(x + width * 0.5), Math.round(y + height * 0.5)];
    } else if (target) {
        targets[name] = target;
    }
    await page.screenshot({ path: shots + name + '.png' });
    await writeFile(shots + 'targets.json', JSON.stringify(targets));
    console.log(name, targets[name]);
};
async function press(name, target) {
    await shot(name, target, 600);
    if (touch) {
        await target.tap();
    } else {
        await target.click();
    }
}
async function choose(button, files) {
    const chooser = page.waitForEvent('filechooser');
    await button.click();
    await (await chooser).setFiles(files);
}
async function save() {
    await press('save', btn(touch ? 'More tools' : 'Save options'));

    const option = page.getByText(/^Save As/).first();
    await shot('save-as', option);
    const download = page.waitForEvent('download');
    await option.click();
    await (await download).saveAs(shots + 'out.pdf');
    const result = await PDFDocument.load(await readFile(shots + 'out.pdf'));
    const nums = execFileSync('pdftotext', [shots + 'out.pdf', '-'], { encoding: 'utf8' }).replace(/[^0-9]/g, '');
    const rotations = result.getPages().map((p) => p.getRotation().angle);
    console.log(nums, rotations);
    return { nums, rotations, result };
}
const text = page.getByText('ATLAS', { exact: true }).first();
const thumb = (n) => page.locator('[data-thumbnail-page="' + n + '"]');
try {
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded', timeout: 30000 });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true, null, { timeout: 30000 });
    const dismiss = page.getByRole('button', { name: /^Dismiss install/ });
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }

    if (task === 'combine-pdfs') {
        await press('start', btn('Combine Files'));
        await shot('choose', btn('Choose Files'));
        await choose(btn('Choose Files'), [await subset('B', [2, 3]), await subset('A', [0, 1])]);
        await page.locator('[data-combine-row]').last().waitFor();
        await press('move', btn('Move down'));
        await shot('order');
        await press('merge', btn('Combine 2 files'));
        await text.waitFor({ state: 'attached' });
        await shot('merged', null, 700);

        const { nums, rotations } = await save();
        if (nums !== '1234' || rotations.some((angle) => angle % 360)) {
            throw new Error('Incorrect PDF pages');
        }
    } else {
        const input =
            task === 'organize-pages'
                ? await subset('Atlas', [0, 2, 1, 3], true)
                : await subset('Atlas', task === 'insert-pages' ? [0, 2, 3] : [0, 1, 2, 3]);
        await choose(btn('Open File'), input);
        await text.waitFor({ state: 'attached' });

        await press('sidebar', btn('Toggle Sidebar'));
        await thumb(2).locator('img,canvas').first().waitFor();
        await shot('thumbs', null, 800);
        if (task === 'number-pages') {
            await press('numbers', btn('Number Pages'));
            await shot('form');
            await page.locator('#page-label-prefix-input').fill('A-');
            await press('apply', btn('Apply numbering'));
            await page.mouse.move(850, 334);
            await shot('applied', null, 750);
            const { result } = await save();
            const labels = result.catalog.lookup(PDFName.of('PageLabels'));
            console.log(String(labels));
            if (labels?.lookup(PDFName.of('Nums'))?.lookup(1)?.lookup(PDFName.of('P'))?.decodeText() !== 'A-') {
                throw new Error('Missing A- labels');
            }
        } else if (task === 'insert-pages') {
            await shot('before', thumb(2));
            await thumb(2).click({ button: 'right' });
            const insert = page.getByText('Insert Pages Before', { exact: true }).first();
            await shot('context', insert);
            await choose(insert, await subset('Second', [1]));
            await shot('inserted', null, 1100);
            const { nums } = await save();
            if (nums !== '1234') {
                throw new Error('Incorrect insertion');
            }
        } else if (task === 'export-pages') {
            await press('check', thumb(1).locator('.pdf-thumbnail-selection-toggle'));
            await press('export', btn('Export Pages'));
            await shot('export-modal', btn('Export Images'));
            const imageDownload = page.waitForEvent('download');
            await btn('Export Images').click();
            const image = await imageDownload;
            await image.saveAs(shots + 'image');
            const bytes = await readFile(shots + 'image');
            if (bytes[0] !== 255 || bytes[1] !== 216) {
                throw new Error('Expected a JPEG download.');
            }
            await shot('format', null, 300);
        } else if (task === 'organize-pages') {
            await shot('begin', null, 600);
            const box = await thumb(2).boundingBox(),
                third = await thumb(3).boundingBox();
            const x = box.x + box.width * 0.5,
                y = box.y + box.height * 0.5,
                end = third.y + third.height - 18;
            await page.mouse.move(x, y);
            await shot('from', [x, y]);
            await page.mouse.down();
            await page.mouse.move(x, end, { steps: 20 });
            await shot('to', [x, end], 130);
            await page.mouse.up();
            await page.mouse.move(710, 390);
            await shot('ordered', null, 1000);
            await press('check', thumb(2).locator('.pdf-thumbnail-selection-toggle'));
            await press('rotate', btn('Rotate Clockwise'));
            await page.mouse.move(710, 390);
            await shot('rotated', null, 1000);
            const { nums, rotations } = await save();
            if (nums !== '1234' || rotations.some((angle) => angle % 360)) {
                throw new Error('Incorrect PDF pages');
            }
        } else {
            await press('annotations', page.getByRole('tab', { name: 'Annotations' }));
            await press('highlight', btn('Highlight'));
            const box = await text.boundingBox();
            const yy = box.y + box.height / 2;
            await page.mouse.move(box.x + 1, yy);
            await shot('word', [box.x, yy]);
            await page.mouse.down();
            await page.mouse.move(box.x + box.width, yy, { steps: 18 });
            await page.mouse.up();
            await shot('marked', null, 650);
            await press('note', btn('Sticky Note'));
            const point = [box.x + box.width + 60, yy + 25];
            await shot('place', point);
            await page.mouse.click(...point);

            await page.getByRole('textbox', { name: 'Write annotation note' }).fill('P. 3?');
            await press('written', btn('Minimize note'));
            await page.mouse.move(882, 603);
            await shot('final-note', null, 750);
            const { result } = await save();
            const notes = result
                .getPage(0)
                .node.Annots()
                .asArray()
                .map((item) => result.context.lookup(item));
            console.log(notes.map((n) => [n.get(PDFName.of('Subtype')).toString(), n.get(PDFName.of('Contents'))?.decodeText()]));
            if (
                !notes.some((n) => n.get(PDFName.of('Subtype')).toString() === '/Highlight') ||
                !notes.some((n) => n.get(PDFName.of('Contents'))?.decodeText() === 'P. 3?')
            ) {
                throw new Error('Missing marks');
            }
        }
    }
} catch (error) {
    await log();
    await shot('error');
    throw error;
} finally {
    await browser.close();
}
