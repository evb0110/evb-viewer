import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';
import { mkdir, stat, writeFile } from 'node:fs/promises';
const base = '.devkit/optimize-pdf';
await mkdir(base, { recursive: true });
const fixture = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
const origin = process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/';
const browser = await chromium.launch();
try {
    const open = async (source, archive = false) => {
        const page = await browser.newPage({
            locale: 'en',
            colorScheme: 'light',
            viewport: { width: 1152, height: 860 },
            deviceScaleFactor: 4,
        });
        page.setDefaultTimeout(15000);
        await page.addInitScript(() => {
            Reflect.set(window, 'showSaveFilePicker', undefined);
            Reflect.set(window, 'showOpenFilePicker', undefined);
        });
        await page.goto(origin, { waitUntil: 'domcontentloaded' });
        await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
        const chooser = page.waitForEvent('filechooser');
        await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
        await (await chooser).setFiles(source);
        await page.locator('.page_container--rendered canvas').first().waitFor();
        const dismiss = page.getByRole('button', { name: /^Dismiss install/ });
        if (await dismiss.isVisible()) {
            await dismiss.click();
        }
        await page.waitForTimeout(720);
        await page.screenshot({ path: base + '/' + (archive ? 'reopened' : 'opened') + '.png' });
        return page;
    };
    const page = await open(fixture);
    const actions = {};
    async function click(name, el) {
        await el.hover();
        await page.waitForTimeout(600);
        const { x, y, width, height } = await el.boundingBox();
        actions[name] = [x, y, width, height].map(Math.round);
        console.log(name, actions[name]);
        await page.screenshot({ path: base + '/' + name + '.png' });
        await el.click();
    }
    const button = (name) => page.getByRole('button', { name, exact: true });
    await click('menu', button('Menu'));
    await click('choose', page.getByRole('menuitem', { name: /^Optimize PDF/ }));
    const dialog = page.getByRole('dialog', { name: 'Optimize PDF' });
    await dialog.waitFor();
    await dialog.getByText('Analyzing contents…').waitFor({ state: 'hidden' });
    await click('preset', dialog.getByRole('radio', { name: /^Balanced/ }));
    await click('run', dialog.getByRole('button', { name: 'Optimize', exact: true }));
    await dialog.getByRole('button', { name: /^Save Copy/ }).waitFor({ timeout: 60000 });
    await dialog.getByText('Rendering preview…').waitFor({ state: 'hidden' });
    await page.waitForTimeout(700);
    console.log('Comparison', await dialog.innerText());
    await page.screenshot({ path: base + '/compare.png' });
    await click('zoom', dialog.getByText('100%', { exact: true }).first());
    await dialog.getByText('Rendering preview…').waitFor({ state: 'hidden' });
    await page.waitForTimeout(850);
    await page.screenshot({ path: base + '/zoomed.png' });
    const file = page.waitForEvent('download');
    await click('save', dialog.getByRole('button', { name: /^Save Copy/ }));
    const out = base + '/result.pdf';
    const download = await file;
    await download.saveAs(out);
    await dialog.waitFor({ state: 'hidden' });
    await page.getByText(download.suggestedFilename(), { exact: true }).first().waitFor({ state: 'attached' });
    await page.locator('.page_container--rendered canvas').first().waitFor();
    await page.waitForTimeout(900);
    await page.screenshot({ path: base + '/saved.png' });
    const pages = (path) => execFileSync('pdfinfo', [path], { encoding: 'utf8' }).match(/^Pages:\s+(\d+)/m)?.[1];
    if ((await stat(out)).size >= (await stat(fixture)).size || pages(out) !== '4' || pages(fixture) !== '4') {
        throw new Error('Invalid result');
    }
    await writeFile(base + '/actions.json', JSON.stringify(actions));
    await page.close();
    await open(out, true);
    console.log('PASS', (await stat(fixture)).size, (await stat(out)).size, pages(out));
} finally {
    await browser.close();
}
