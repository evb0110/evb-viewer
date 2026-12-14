// Capture real, isolated browser sessions. Keep the original scan read-only.
import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';

const root = '.devkit/scans';
await mkdir(root, { recursive: true });
const scan = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
const browser = await chromium.launch();
const button = (p, name) => p.getByRole('button', { name, exact: true }).last();
const text = (p, name) => p.getByText(name, { exact: true }).last();
async function open(touch = false) {
    const p = await browser.newPage({
        viewport: touch ? { width: 390, height: 844 } : { width: 1540, height: 980 },
        deviceScaleFactor: 2,
        locale: 'en-US',
        hasTouch: touch,
        isMobile: touch,
        colorScheme: 'light',
    });
    await p.addInitScript(() => {
        // Exercise standard browser downloads without opening a system dialog.
        Reflect.set(window, 'showSaveFilePicker', undefined);
        Reflect.set(window, 'showOpenFilePicker', undefined);
    });
    await p.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await p.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const chooser = p.waitForEvent('filechooser');
    await button(p, 'Open File').click();
    await (await chooser).setFiles(scan);
    await p.locator('.page_container--rendered canvas').first().waitFor();
    if (!touch) {
        const hint = button(p, 'Dismiss install desktop app hint');
        if (await hint.isVisible()) {
            await hint.click();
        }
    }
    return p;
}

function recorder(p, slug) {
    const shots = [];
    return async (step, rect, target = null, click = false) => {
        await p.waitForTimeout(300);
        const box = target ? await target.boundingBox() : null;
        const point = box ? [box.x + box.width / 2, box.y + box.height / 2] : null;
        const file = slug + shots.length + '.png';
        await p.screenshot({ path: root + '/' + file });
        shots.push({ step, rect, point, file });
        console.log(file, point);
        await writeFile(root + '/' + slug + '.json', JSON.stringify(shots));
        if (click) {
            if (p.viewportSize().width === 390) {
                await target.tap();
            } else {
                await target.click();
            }
        }
    };
}

async function ocr() {
    const p = await open();
    const snap = recorder(p, 'searchable-pdf');
    const dialog = p.getByRole('dialog').first();
    await snap(1, [1100, 0, 440, 310], button(p, 'OCR'), true);
    await snap(1, [196, 59, 504, 360], text(dialog, 'All pages (4)'), true);
    const lang = [770, 132, 544, 414];
    await snap(2, lang, text(dialog, 'German'), true);
    await snap(2, lang, text(dialog, 'English'), true);
    await snap(2, lang);
    await snap(3, [906, 660, 445, 316], button(dialog, 'Download and start OCR'), true);
    await p.locator('.document-activity-row[data-activity-kind="ocr"]').first().waitFor();
    await snap(3, [1100, 676, 440, 304]);
    await button(p, 'Save').waitFor();
    await p.waitForFunction(
        () => !document.querySelector('.document-activity-row[data-activity-kind="ocr"]') && document.body.innerText.includes('Edessa'),
        null,
        { timeout: 160000 },
    );
    const download = p.waitForEvent('download');
    await snap(3, [0, 0, 420, 304], button(p, 'Save'), true);
    const result = root + '/result.pdf';
    await (await download).saveAs(result);
    if (!execFileSync('pdftotext', [result, '-'], { encoding: 'utf8' }).includes('Edessa')) {
        throw new Error('OCR not saved');
    }
    await p.keyboard.press('Control+f');
    await p.getByPlaceholder('Search...').fill('Edessa');
    await p.keyboard.press('Enter');
    await p.locator('button.document-search-result').first().waitFor();
    await snap(4, [0, 88, 410, 296], p.locator('button.document-search-result').first(), true);
    await p.waitForTimeout(800);
    await snap(4, [390, 284, 514, 370]);
    await review(p);
    await p.close();
}
async function review(p) {
    const snap = recorder(p, 'review-to-docx');
    await snap(1, [1100, 0, 440, 310], button(p, 'Text Review'), true);
    const line = p.locator('textarea').nth(3);
    await line.waitFor();
    const original = await line.inputValue();
    if (!original.includes(') acobitische')) {
        throw new Error('Recheck actual OCR before teaching this correction.');
    }
    const box = await line.boundingBox();
    const region = [960, Math.round(box.y) - 83, 435, 305];
    await line.click();
    await snap(2, region);
    await line.fill(original.replace(') acobitische', 'jacobitische'));
    await snap(2, region);
    await snap(3, [1020, 72, 510, 366], button(p, 'Export DOCX'), true);
    const dialog = p.getByRole('dialog').first();
    await snap(3, [476, 294, 588, 422], text(dialog, 'Current page (1)'), true);
    const file = p.waitForEvent('download');
    await snap(3, [476, 294, 588, 422], button(dialog, 'Export DOCX'), true);
    const dest = root + '/result.docx';
    await (await file).saveAs(dest);
    const xml = execFileSync('unzip', ['-p', dest, 'word/document.xml'], { encoding: 'utf8' });
    if (!xml.replace(/<[^>]+>/g, '').includes('einen, jacobitische')) {
        throw new Error('Missing correction');
    }
    await snap(4, [1054, 632, 486, 348]);
}
async function compact() {
    const p = await open(true);
    const snap = recorder(p, 'clean-scans');
    await snap(1, [0, 0, 390, 280], button(p, 'More tools'), true);
    const clean = text(p, 'Scan cleanup');
    await clean.scrollIntoViewIfNeeded();
    const box = await clean.boundingBox();
    await snap(1, [0, Math.min(564, Math.round(box.y) - 140), 390, 280], clean, true);
    await p.getByText('4 source pages → 4 output pages', { exact: true }).first().waitFor({ timeout: 60000 });
    await p.waitForTimeout(2100);
    await snap(2, [0, 0, 390, 280], text(p, 'Original'), true);
    await snap(2, [0, 0, 390, 280], text(p, 'Cleaned'), true);
    await snap(2, [0, 0, 390, 280]);
    await snap(3, [0, 564, 390, 280], button(p, 'Clean up'), true);
    await button(p, 'Save as…').waitFor({ timeout: 90000 });
    const download = p.waitForEvent('download');
    await snap(4, [0, 564, 390, 280], button(p, 'Save as…'), true);
    await (await download).saveAs(root + '/cleaned.pdf');
    await p.close();
}
async function crop() {
    const p = await open(true);
    const snap = recorder(p, 'crop-pages');
    await snap(1, [0, 0, 390, 280], button(p, 'More tools'), true);
    const item = text(p, 'Crop Pages');
    await item.scrollIntoViewIfNeeded();
    const box = await item.boundingBox();
    await snap(1, [0, Math.min(564, Math.round(box.y) - 140), 390, 280], item, true);
    const session = await p.context().newCDPSession(p);
    for (let i = 0; i <= 10; i++) {
        await session.send('Input.dispatchTouchEvent', {
            type: i ? 'touchMove' : 'touchStart',
            touchPoints: [{ x: 31 + i * 32.8, y: 91 + i * 47 }],
        });
        if (i === 10 || i === 4) {
            await snap(2, [0, 55, 390, 555]);
        }
    }
    await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await snap(3, [0, 366, 390, 280], text(p, 'Current page (1)'), true);
    await snap(3, [0, 460, 390, 280], button(p, 'Apply Crop'), true);
    await p.waitForTimeout(1200);
    await button(p, 'More tools').click();
    const save = text(p, 'Save As...');
    await save.scrollIntoViewIfNeeded();
    const download = p.waitForEvent('download');
    await snap(4, [0, 0, 390, 280], save, true);
    await (await download).saveAs(root + '/cropped.pdf');
    await p.close();
}
try {
    const tasks = { ocr, compact, crop };
    for (const name of process.argv.slice(2)) {
        await tasks[name]();
    }
} finally {
    await browser.close();
}
