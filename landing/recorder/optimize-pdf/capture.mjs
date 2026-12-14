import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';
import { mkdir, stat, writeFile } from 'node:fs/promises';
const base = '.devkit/optimize-pdf';
await mkdir(base, { recursive: true });
const fixture = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
const touch = process.argv.includes('touch');
const browser = await chromium.launch();
try {
    const page = await browser.newPage({
        locale: 'en',
        colorScheme: 'light',
        viewport: touch ? { width: 390, height: 844 } : { width: 1280, height: 920 },
        deviceScaleFactor: 2,
        hasTouch: touch,
        isMobile: touch,
    });
    page.setDefaultTimeout(15000);
    const actions = [];
    async function click(name, el) {
        if (!touch) {
            await el.hover();
        }
        await page.waitForTimeout(460);
        const box = await el.boundingBox();
        console.log(name, box);
        actions.push({ name, ...box });
        if (!touch) {
            await page.screenshot({ path: base + '/' + name + '.png' });
            await el.click();
        } else {
            await el.tap();
        }
    }
    await page.addInitScript(() => {
        Reflect.set(window, 'showSaveFilePicker', undefined);
        Reflect.set(window, 'showOpenFilePicker', undefined);
    });
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
    await (await chooser).setFiles(fixture);
    await page.locator('.page_container--rendered canvas').first().waitFor();
    const dismiss = page.getByRole('button', { name: /^Dismiss install/ });
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
    const button = (name) => page.getByRole('button', { name, exact: true });
    await click('menu', button(touch ? 'More tools' : 'Menu'));
    await click('choose', page.getByRole('menuitem', { name: /^Optimize PDF/ }));
    const dialog = page.getByRole('dialog', { name: 'Optimize PDF' });
    await dialog.waitFor();
    await dialog.getByText('Analyzing contents…').waitFor({ state: 'hidden' });
    await click('preset', dialog.getByRole('radio', { name: /^Balanced/ }));
    await click('run', dialog.getByRole('button', { name: 'Optimize', exact: true }));
    await dialog.getByRole('button', { name: /^Save Copy/ }).waitFor({ timeout: 60000 });
    await dialog.getByText('Rendering preview…').waitFor({ state: 'hidden' });
    const file = page.waitForEvent('download');
    await click('save', dialog.getByRole('button', { name: /^Save Copy/ }));
    const out = base + '/result.pdf';
    await (await file).saveAs(out);
    const pages = (path) => execFileSync('pdfinfo', [path], { encoding: 'utf8' }).match(/^Pages:\s+(\d+)/m)?.[1];
    if ((await stat(out)).size >= (await stat(fixture)).size || pages(out) !== '4' || pages(fixture) !== '4') {
        throw new Error('Invalid result');
    }
    if (!touch) {
        await writeFile(base + '/actions.json', JSON.stringify(actions));
    }
    console.log((await stat(out)).size);
} finally {
    await browser.close();
}
