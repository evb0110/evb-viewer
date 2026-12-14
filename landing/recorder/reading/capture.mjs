import { mkdir, writeFile, readFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { PDFDocument, PDFName, StandardFonts, rgb } from 'pdf-lib';

const dir = '.devkit/reading';
await mkdir(dir, { recursive: true });
const browser = await chromium.launch();
async function capture(touch, mixed) {
    const name = mixed ? 'Tides' : 'Coast';
    const stem = dir + '/' + name + (touch ? '-phone' : '');
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.HelveticaBold);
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
        if (mixed && i % 2) {
            p.scale(0.5, 0.5);
        }
    }
    const fixture = dir + '/' + name + '.pdf';
    await writeFile(fixture, await pdf.save());
    const page = await browser.newPage({
        locale: 'en',
        viewport: touch ? { width: 390, height: 844 } : { width: 1200, height: 1440 },
        deviceScaleFactor: 1.5,
        hasTouch: touch,
        isMobile: touch,
        colorScheme: 'light',
    });
    page.setDefaultTimeout(6500);
    const shot = async (frame, ms = 430) => {
        await page.waitForTimeout(ms);
        await page.screenshot({ path: stem + '-' + frame + '.png' });
    };
    const button = (name) => page.getByRole('button', { name, exact: true }).first();
    const item = (name) => page.getByRole('menuitem', { name, exact: true }).first();
    const rects = () =>
        page.locator('.page_container[data-page]').evaluateAll((els) =>
            els.slice(0, 4).map((el) => {
                const { x, y, width, height } = el.getBoundingClientRect();
                return [x, y, width, height].map(Math.round);
            }),
        );
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const dialog = page.waitForEvent('filechooser');
    await button('Open File').click();
    await (await dialog).setFiles(fixture);
    await page.getByText('BAYVIEW', { exact: true }).first().waitFor({ state: 'attached' });
    const dismiss = page.getByRole('button', { name: /^Dismiss install/i });
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
    await shot('open', 650);
    const zoomMenu = async () => {
        if (touch) {
            await button('More tools').tap();
        } else {
            await page.locator('.zoom-controls-display:visible').first().click();
        }
    };
    const change = async (what) => {
        const target = touch ? item(what) : button(what);
        if (touch) {
            await target.tap();
        } else {
            await target.click();
        }
        await page.mouse.move(0, 600);
        await page.waitForTimeout(350);
        if (await page.locator('.zoom-dropdown:visible').count()) {
            await page.keyboard.press('Escape');
        }
    };
    console.log(stem, 'before', await rects());
    const before = await rects();
    await zoomMenu();
    if (touch) {
        const target = item(mixed ? 'Equalize page widths' : 'Facing (First Page Single)');
        await target.evaluate((el) => el.scrollIntoView({ block: 'center' }));
        console.log('touch target', await target.boundingBox());
    }
    await shot('view');
    if (mixed) {
        await change('Equalize page widths');
        await shot('even', 650);
        console.log('even', await rects());
    } else {
        await change('Facing (First Page Single)');
        await shot('cover', 650);
        console.log('cover', await rects());
    }
    const after = await rects();
    if (mixed) {
        if (before[0][2] <= before[1][2] * 1.9 || after[0][2] !== after[1][2]) {
            throw new Error('Unequal widths');
        }
    } else if (after[1][1] !== after[2][1] || after[0][1] >= after[1][1]) {
        throw new Error('Missing cover and spread');
    }

    if (!mixed) {
        await zoomMenu();
        await change('Single Page');
        const act = async (el) => (touch ? el.tap() : el.click());
        const tab = (name) => page.getByRole('tab', { name, exact: true });
        if (!touch) {
            await page.locator('.tab-label').first().click({ button: 'right' });
            await shot('split');
            await item('Split Right').click();
            await shot('both', 800);
            const offsets = () =>
                page.locator('.page_container[data-page="1"]').evaluateAll((els) => els.map((el) => el.getBoundingClientRect().y));
            const beforeScroll = await offsets();
            await page.mouse.move(875, 420);
            await page.mouse.wheel(0, 656);
            await shot('different', 700);
            const afterScroll = await offsets();
            if (afterScroll.length !== 2 || beforeScroll[0] !== afterScroll[0] || beforeScroll[1] - afterScroll[1] < 300) {
                throw Error('Independent reading positions failed');
            }
            await page.locator('.tab-close').last().click();
            await shot('joined');
        }
        await act(button('Toggle Sidebar'));
        await shot('sidebar');
        await act(tab('Search'));
        await shot('search');
        await page.getByRole('textbox').first().fill('BAY');
        await page.keyboard.press('Enter');
        await button('Match 1 01 BAYVIEW').waitFor();
        await shot('bay');
        await act(button('Whole word'));
        await shot('selected');
        await act(button('Search'));
        await button('Match 1 01 BAYVIEW').waitFor({ state: 'hidden' });
        await shot('whole', 650);
        if ((await page.getByRole('button', { name: /^Match 1 / }).count()) !== 3) {
            throw Error('Expected three exact hits');
        }
        await act(button('Match 1 02 BAY'));
        await shot('jump');
        if (touch) {
            await button('Close search').tap();
            await button('Toggle Sidebar').tap();
        }
        await act(tab('Bookmarks'));
        await shot('empty');
        await act(button('Enter bookmark edit mode'));
        await shot('edit');
        await act(button('Add top-level bookmark'));
        await shot('new');
        await page.getByRole('textbox').first().fill('Lagoon');
        await page.keyboard.press('Enter');
        await shot('typed');
        await act(button('Exit bookmark edit mode'));
        await shot('named');
        await button('Lagoon').waitFor();
        if (touch) {
            await button('Close').tap();
            await button('More tools').tap();
            await shot('save-menu');
        }
        if (!touch) {
            const download = page.waitForEvent('download');
            await button('Save').click();
            const result = dir + '/bookmarked.pdf';
            await (await download).saveAs(result);
            await shot('save');
            const saved = await PDFDocument.load(await readFile(result));
            const first = saved.catalog.lookup(PDFName.of('Outlines')).lookup(PDFName.of('First'));
            if (
                first.lookup(PDFName.of('Title')).decodeText() !== 'Lagoon' ||
                first.lookup(PDFName.of('Dest')).get(0) !== saved.getPage(1).ref
            ) {
                throw Error('Bookmark did not point to page 2');
            }
            console.log('Checked saved Lagoon bookmark on page 2');
        }
    }
    await page.close();
}
try {
    for (const mixed of [true, false]) {
        for (const touch of [false, true]) {
            await capture(touch, mixed);
        }
    }
} finally {
    await browser.close();
}
