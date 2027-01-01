import { execFileSync } from 'node:child_process';
import { mkdir, stat, writeFile } from 'node:fs/promises';
import { bounds, chooseFiles, createAppTranslator, dismissInstallHint, launchChrome, openViewerPage } from '../guides/browser.mjs';

const base = '.devkit/optimize-pdf';
await mkdir(base, { recursive: true });
const fixture = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
const t = await createAppTranslator('en');
const browser = await launchChrome();
try {
    const open = async (source, archive = false) => {
        const page = await openViewerPage(browser, { viewport: { width: 1152, height: 860 }, locale: 'en' });
        await chooseFiles(page, page.getByRole('button', { name: t('toolbar.openPdf'), exact: true }).first(), source);
        await page.locator('.page_container--rendered canvas').first().waitFor();
        await dismissInstallHint(page, t);
        await page.waitForTimeout(720);
        await page.screenshot({ path: base + '/' + (archive ? 'reopened' : 'opened') + '.png' });
        return page;
    };
    const page = await open(fixture);
    const actions = {};
    async function click(name, el) {
        await el.hover();
        await page.waitForTimeout(600);
        actions[name] = await bounds(el);
        console.log(name, actions[name]);
        await page.screenshot({ path: base + '/' + name + '.png' });
        await el.click();
    }
    const button = (name) => page.getByRole('button', { name, exact: true });
    const optimizeTitle = t('optimizePdf.title');
    await click('menu', button(t('toolbar.appMenu')));
    await click('choose', page.getByRole('menuitem', { name: new RegExp('^' + optimizeTitle) }));
    const dialog = page.getByRole('dialog', { name: optimizeTitle });
    await dialog.waitFor();
    await dialog.getByText(t('optimizePdf.summary.inspecting')).waitFor({ state: 'hidden' });
    await click('preset', dialog.getByRole('radio', { name: new RegExp('^' + t('optimizePdf.presets.balancedScanned.label')) }));
    await click('run', dialog.getByRole('button', { name: t('optimizePdf.optimizeAction'), exact: true }));
    const saveCopy = dialog.getByRole('button', { name: t('optimizePdf.saveCopyAction'), exact: true });
    await saveCopy.waitFor({ timeout: 60000 });
    await dialog.getByText(t('optimizePdf.preview.loading')).waitFor({ state: 'hidden' });
    await page.waitForTimeout(700);
    console.log('Comparison', await dialog.innerText());
    await page.screenshot({ path: base + '/compare.png' });
    await click('zoom', dialog.getByText('100%', { exact: true }).first());
    await dialog.getByText(t('optimizePdf.preview.loading')).waitFor({ state: 'hidden' });
    await page.waitForTimeout(850);
    await page.screenshot({ path: base + '/zoomed.png' });
    const file = page.waitForEvent('download');
    await click('save', saveCopy);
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
