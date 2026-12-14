// Capture: pnpm exec tsx landing/recorder/recordViewerWeb.mjs [en-light ...]
// Disposable contexts on the released web app. Only the bundled public-domain PDF is opened.
// Record real rendered pixels, including the canvas, selected states and OCR/search results.
import { strict as assert } from 'node:assert';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const here = fileURLToPath(new URL('.', import.meta.url));
const output = path.resolve(here, '../../.devkit/films/released');
const source = readFileSync(path.join(here, 'documents/noldeke-1880-raw-scan.pdf'));
const names = ['en', 'ru', 'fr', 'de', 'es', 'it', 'pt', 'pt-BR', 'nl'].flatMap((locale) =>
    ['light', 'dark'].map((theme) => ({ locale, theme, variant: `${locale}-${theme}` })),
);
const asked = process.argv.slice(2);
assert(asked.every((name) => names.some((option) => option.variant === name)));
const jobs = names.filter((job) => !asked.length || asked.includes(job.variant));
const viewport = { width: 1280, height: 800 };

async function record(browser, { locale, theme, variant }) {
    const t = (await import(`../../packages/i18n-app/messages/${locale === 'pt-BR' ? 'ptBr' : locale}.ts`)).default;
    const folder = path.join(output, variant);
    mkdirSync(folder, { recursive: true });
    const manifest = path.join(folder, 'take.json');
    // A failed retry must never leave a valid manifest pointing at a mix of old and new frames.
    rmSync(manifest, { force: true });
    const context = await browser.newContext({ viewport, locale, colorScheme: theme, deviceScaleFactor: 1.5, reducedMotion: 'reduce' });
    const page = await context.newPage();
    const steps = [];
    const snap = async (name, frames, options = {}) => {
        const file = name + '.png';
        await page.screenshot({ path: path.join(folder, file), animations: 'disabled', caret: 'hide' });
        steps.push({ file, frames, ...options });
        console.log(variant, name);
    };
    const center = async (item) => {
        await item.scrollIntoViewIfNeeded();
        const rect = await item.boundingBox();
        assert(rect);
        return [rect.x + rect.width / 2, rect.y + rect.height / 2];
    };
    const button = (name) => page.getByRole('button', { name, exact: true }).first();
    const click = async (item, name, frames) => {
        const cursor = await center(item);
        await snap(name, frames, { cursor, click: true });
        await item.click();
    };
    const more = async (name, label) => {
        await click(button(t.toolbar.moreTools), name + '-menu', 18);
        const item = page.getByRole('menuitem', { name: label, exact: true }).first();
        await item.waitFor();
        await page.waitForTimeout(250);
        await click(item, name, 30);
    };
    const park = () => page.mouse.move(1190, 76);
    try {
        // Use the supported input picker, with fresh preferences and no recent files.
        const url = 'https://web.evb-viewer.com/';
        await context.addCookies([
            { url, name: 'nuxt-color-mode', value: theme },
            { url, name: 'i18n_redirected', value: locale },
        ]);
        await page.addInitScript(() => {
            if (window === window.top) {
                sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            }
        });
        await page.goto(url, { waitUntil: 'domcontentloaded' });
        await button(t.toolbar.openPdf).waitFor({ timeout: 45000 });
        await page.waitForFunction(() => window.__appReady === true);
        await page.evaluate(() => document.fonts.ready);
        const html = page.locator('html');
        const classes = await html.getAttribute('class');
        const language = await html.getAttribute('lang');
        console.log(variant, 'loaded', classes, language);
        assert.equal(classes.includes('dark'), theme === 'dark');
        const dismiss = page.locator('.browser-install-dismiss');
        await dismiss.click();
        await dismiss.waitFor({ state: 'hidden' });
        const chooser = page.waitForEvent('filechooser');
        await button(t.toolbar.openPdf).click();
        await (
            await chooser
        ).setFiles({ name: 'Nöldeke - Kurzgefasste syrische Grammatik (1880).pdf', mimeType: 'application/pdf', buffer: source });
        const rendered = page.locator('.page_container--rendered canvas').first();
        await rendered.waitFor();
        await park();
        await page.waitForTimeout(850);
        if (await dismiss.isVisible()) {
            await dismiss.click();
        }
        const start = await rendered.boundingBox();
        assert(start && Math.abs(start.width - 1225) < 20 && Math.abs(start.y - 114) < 3, JSON.stringify(start));
        await snap('scan', 36);
        await more('cleanup', t.scanCleanup.button);
        await page.locator('.scan-cleanup-surface[data-detection-status="completed"]').waitFor({ timeout: 90000 });
        const comparison = page.getByRole('radiogroup', { name: t.scanCleanup.preview.comparison });
        const compare = (label) => comparison.getByRole('radio', { name: label, exact: true });
        const original = compare(t.scanCleanup.preview.original);
        const cleaned = compare(t.scanCleanup.preview.cleaned);
        await cleaned.waitFor();
        await park();
        await page.waitForTimeout(900);
        assert.equal(await cleaned.getAttribute('aria-checked'), 'true');
        await snap('workspace', 42, { fade: 8 });
        await click(original, 'choose-original', 22);
        await page.waitForTimeout(480);
        assert.equal(await original.getAttribute('aria-checked'), 'true');
        await snap('original', 29, { fade: 5 });
        await click(cleaned, 'choose-cleaned', 17);
        await park();
        await page.waitForTimeout(640);
        assert.equal(await cleaned.getAttribute('aria-checked'), 'true');
        await snap('cleaned', 45, { fade: 5 });
        await click(button(t.scanCleanup.cleanUp), 'apply', 22);
        await page.locator('.tab-close').nth(1).waitFor({ timeout: 90000 });
        await rendered.waitFor();
        await park();
        await page.waitForTimeout(1100);
        await snap('saved', 40, { fade: 8 });
        await more('ocr', t.ocr.button);
        const dialog = page.getByRole('dialog').first();
        await dialog.waitFor();
        await page.getByText(t.scanCleanup.completedTitle, { exact: true }).first().waitFor({ state: 'hidden' });
        await park();
        await page.waitForTimeout(500);
        const selected = dialog.locator('[data-language-code] button[aria-checked=true]');
        const german = dialog.getByRole('checkbox').filter({ has: page.getByText('deu', { exact: true }) });
        await german.waitFor();
        assert.equal(await dialog.locator('[role=radio][value=all]').getAttribute('aria-checked'), 'true');
        await snap('dialog', 39, { fade: 6 });
        if ((await german.getAttribute('aria-checked')) !== 'true') {
            await click(german, 'select-german', 28);
            await page.waitForTimeout(500);
        }
        const english = dialog.getByRole('checkbox').filter({ has: page.getByText('eng', { exact: true }) });
        if ((await english.getAttribute('aria-checked')) === 'true') {
            await click(english, 'remove-english', 22);
            await page.waitForTimeout(400);
        }
        assert.equal(await german.getAttribute('aria-checked'), 'true');
        assert.equal(await selected.count(), 1);
        const run = dialog.getByRole('button', { name: t.ocr.languagePicker.downloadAndStart, exact: true });
        await click(run, 'start', 36);
        await dialog.waitFor({ state: 'hidden' });
        await park();
        const progress = page.locator('.document-activity-row[data-activity-kind=ocr]');
        const complete = page.getByText(t.ocr.complete, { exact: true }).first();
        await progress.waitFor();
        await page.waitForTimeout(350);
        await snap('progress', 34, { fade: 6 });
        await complete.waitFor({ timeout: 120000 });
        await page.waitForTimeout(250);
        await snap('recognized', 44, { fade: 5 });
        await complete.waitFor({ state: 'hidden' });
        await click(button(t.zoom.fitWidth), 'fit-width', 21);
        await page.waitForTimeout(700);
        await snap('fit', 18, { fade: 6 });
        await page.keyboard.press('ControlOrMeta+f');
        const search = page.locator('.document-search-bar input:visible').first();
        await search.waitFor();
        await page.waitForTimeout(600);
        await snap('search', 22, { cursor: await center(search) });
        for (const [index, letter] of [...'Edessa'].entries()) {
            await search.pressSequentially(letter);
            await snap('type-' + index, 5);
        }
        await search.press('Enter');
        const hits = page.locator('button.document-search-result');
        await hits.nth(1).waitFor({ timeout: 15000 });
        await page.waitForTimeout(900);
        const text = await hits.allTextContents();
        assert.equal(text.length, 2);
        assert(text.every((hit) => hit.includes('Edessa')));
        await snap('first', 54);
        await click(hits.nth(1), 'choose-second', 22);
        await park();
        await page.waitForTimeout(970);
        await snap('second', 76);
        const build = await page.evaluate(() =>
            Array.from(document.scripts, (s) => s.src)
                .filter((s) => s.includes('/_nuxt/'))
                .slice(0, 2),
        );
        writeFileSync(manifest, JSON.stringify({ variant, build, start, steps }, null, 2));
    } catch (error) {
        await page.screenshot({ path: path.join(folder, 'failure.jpg') }).catch(() => {});
        throw new Error('Could not record ' + variant, { cause: error });
    } finally {
        await context.close();
    }
}

const browser = await chromium.launch({ headless: true, channel: 'chrome' });
try {
    for (const job of jobs) {
        await record(browser, job);
    }
} finally {
    await browser.close();
}
