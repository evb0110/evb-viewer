import { execFileSync } from 'node:child_process';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { PDFDocument, PDFName, degrees } from 'pdf-lib';
import { chromium } from 'playwright';
import { fixture } from '../extract-pages/atlas.mjs';

const [, , task, mode] = process.argv;
const touch = mode === 'touch';
const tasks = [
    'print-pages',
    'insert-image',
    'add-text-arrow',
    'organize-pages',
    'insert-pages',
    'annotate-pdf',
    'export-pages',
    'number-pages',
    'combine-pdfs',
];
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
async function reopen() {
    const reopened = await browser.newPage({ viewport: { width: 1120, height: 900 }, locale: 'en' });
    await reopened.addInitScript(() => Reflect.set(window, 'showOpenFilePicker', undefined));
    await reopened.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await reopened.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const picker = reopened.waitForEvent('filechooser');
    await reopened.getByRole('button', { name: 'Open File', exact: true }).first().click();
    await (await picker).setFiles(shots + 'out.pdf');
    await reopened.getByText('ATLAS', { exact: true }).first().waitFor({ state: 'attached' });
    await reopened.getByRole('button', { name: 'Toggle Sidebar' }).first().click();
    await reopened.getByRole('tab', { name: 'Annotations' }).first().click();
    await reopened.waitForTimeout(900);
    await reopened.screenshot({ path: shots + 'reopened.png' });
    const expected = task === 'insert-image' ? ['Image'] : ['A1', 'Arrow'];
    for (const label of expected) {
        await reopened.getByText(label, { exact: true }).first().waitFor({ state: 'visible', timeout: 5000 });
    }
    await reopened.close();
}
const text = page.getByText('ATLAS', { exact: true }).first();
const thumb = (n) => page.locator('[data-thumbnail-page="' + n + '"]');
try {
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    if (task === 'print-pages') {
        // A disposable browser context, including its rendered sheet frame.
        // Replace native handoff before any viewer code runs; never talk to a printer.
        await page.addInitScript(() => {
            Object.defineProperty(window, 'print', {
                configurable: false,
                writable: false,
                value: () => {
                    document.documentElement.dataset.capturedSheet = 'true';
                },
            });
        });
    }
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
        if (task === 'print-pages') {
            await press('print', btn('Print'));
            const dialog = page.getByRole('dialog');
            const field = dialog.getByRole('textbox', { name: 'Page range' });
            await shot('range', field);
            await field.fill('2-3');
            await shot('typed');
            await press('facing', btn('Facing pages'));
            await dialog.getByText(/^Printing 2 pages with Facing pages/).waitFor();
            await shot('spread');
            const proceed = dialog.getByRole('button', { name: 'Print...', exact: true });
            await shot('proceed', proceed);
            await proceed.click();
            const frame = page.frameLocator('iframe[srcdoc]');
            // The browser has already laid out both pages in a single image.
            const image = frame.locator('html[data-captured-sheet="true"] img');
            await image.first().waitFor({ state: 'attached', timeout: 18000 });
            if ((await image.count()) !== 1) {
                throw new Error('Expected one print sheet');
            }
            const data = await image.evaluate((img) => {
                const canvas = document.createElement('canvas');
                canvas.width = 1120;
                canvas.height = Math.round((canvas.width * img.naturalHeight) / img.naturalWidth);
                const ctx = canvas.getContext('2d');
                ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
                // In Atlas, the bottom edge of sheet 2 is red and 3 is teal.
                const y = Math.round(canvas.height * 0.66);
                const [red2, green2] = ctx.getImageData(280, y, 1, 1).data;
                const [red3, green3] = ctx.getImageData(840, y, 1, 1).data;
                if (!(red2 > green2 && green3 > red3)) {
                    throw new Error('Expected Atlas 2 on the left and 3 on the right');
                }
                return canvas.toDataURL('image/png');
            });
            await writeFile(shots + 'sheet.png', Buffer.from(data.split(',')[1], 'base64'));
        } else if (task === 'insert-image') {
            await page.mouse.move(567, 254);
            await shot('location', [567, 254]);
            await page.mouse.click(567, 254, { button: 'right' });

            const icon = page.getByText(/^Insert Image from File/).first();
            await shot('insert', icon);
            await choose(icon, '.devkit/extract-pages/art2.png');
            await shot('position', [687, 338], 600);
            await page.mouse.move(687, 338);
            await page.mouse.down();
            await page.mouse.move(617, 289, { steps: 10 });
            await page.mouse.up();
            await shot('smaller', [532, 230]);
            await page.mouse.move(532, 230);
            await page.mouse.down();
            await page.mouse.move(602, 291, { steps: 12 });
            await page.mouse.up();
            await press('place-image', btn('Apply to Page'));
            await page.mouse.move(810, 450);
            await shot('applied-image', null, 800);
            const { result } = await save();
            const image = result
                .getPage(0)
                .node.Annots()
                ?.asArray()
                .map((item) => result.context.lookup(item))
                .find((n) => n.get(PDFName.of('Subtype')).toString() === '/Stamp');
            if (!image?.lookup(PDFName.of('AP'))?.lookup(PDFName.of('N'))) {
                throw new Error('Missing image appearance');
            }
            await reopen();
        } else if (task === 'add-text-arrow') {
            await press('annotations', page.getByRole('tab', { name: 'Annotations' }));
            await press('text', btn('Text'));
            await shot('place-text', [592, 210]);
            await page.mouse.click(592, 210);
            const editor = page.locator('[contenteditable="true"]:visible').first();
            await editor.fill('A1');
            await shot('entered');
            await page.mouse.click(748, 410);
            await press('arrow', btn('Arrow'));
            await page.mouse.move(638, 236);
            await shot('tail', [638, 236]);
            await page.mouse.down();
            await page.mouse.move(751, 274, { steps: 16 });
            await page.mouse.up();
            await shot('tip', [751, 274]);
            await page.mouse.click(730, 380);
            await shot('marked');
            const { result } = await save();
            const notes = result
                .getPage(0)
                .node.Annots()
                .asArray()
                .map((item) => result.context.lookup(item));
            if (
                !notes.some(
                    (n) => n.get(PDFName.of('Subtype')).toString() === '/FreeText' && n.get(PDFName.of('Contents'))?.decodeText() === 'A1',
                ) ||
                !notes.some((n) => n.get(PDFName.of('Subtype')).toString() === '/Line' && String(n.get(PDFName.of('LE'))).includes('Arrow'))
            ) {
                throw new Error('Missing label or arrow');
            }
            await reopen();
        } else if (task === 'number-pages') {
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
