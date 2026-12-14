import { mkdir, writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { PDFDocument, StandardFonts, rgb } from 'pdf-lib';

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
            for (let x = 0; x <= 600; x += 5) d += 'L ' + x + ' ' + (-100 - 32 * Math.sin(i + j + x / 65) + j * 30) + ' ';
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
    if (await dismiss.isVisible()) await dismiss.click();
    await shot('open', 650);
    const zoomMenu = async () => {
        if (touch) await button('More tools').tap();
        else await page.locator('.zoom-controls-display:visible').first().click();
    };
    const change = async (what) => {
        const target = touch ? item(what) : button(what);
        if (touch) await target.tap();
        else await target.click();
        await page.mouse.move(0, 600);
        await page.waitForTimeout(350);
        if (await page.locator('.zoom-dropdown:visible').count()) await page.keyboard.press('Escape');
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
        if (before[0][2] <= before[1][2] * 1.9 || after[0][2] !== after[1][2]) throw new Error('Unequal widths');
    } else if (after[1][1] !== after[2][1] || after[0][1] >= after[1][1]) {
        throw new Error('Missing cover and spread');
    }
    await page.close();
}
try {
    for (const mixed of [true, false]) for (const touch of [false, true]) await capture(touch, mixed);
} finally {
    await browser.close();
}
