import { chromium } from 'playwright';
const dir = '.devkit/reading';
const browser = await chromium.launch();
try {
    const page = await browser.newPage({
        locale: 'en',
        viewport: { width: 1210, height: 830 },
        deviceScaleFactor: 1.5,
        colorScheme: 'light',
    });
    page.setDefaultTimeout(10000);
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
    });
    const shot = async (label) => {
        await page.waitForTimeout(650);
        await page.screenshot({ path: dir + '/resume-' + label + '.png' });
    };
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const dismiss = page.getByRole('button', { name: /^Dismiss install/i });
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
    await shot('start');
    await page.locator('.rail-item', { hasText: 'Settings' }).click();
    const remember = page.getByRole('switch', { name: 'Reopen documents where I left off' });
    await remember.scrollIntoViewIfNeeded();
    await shot('settings');
    console.log('switch', await remember.boundingBox(), await remember.getAttribute('aria-checked'));
    await remember.click();
    await shot('on');
    await page.locator('.rail-item', { hasText: 'Recent Files' }).click();
    const file = page.waitForEvent('filechooser');
    await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
    await (await file).setFiles(dir + '/Coast.pdf');
    const indicator = page.locator('.page-controls-display').first();
    await page.getByText('BAY', { exact: true }).first().waitFor({ state: 'attached' });
    await indicator.waitFor();
    await shot('open');
    await indicator.click();
    await page.locator('.page-controls-inline-input').fill('4');
    await shot('jump');
    await page.keyboard.press('Enter');
    await shot('four');
    console.log('before close', await indicator.innerText());
    await page.getByRole('button', { name: 'Close Tab', exact: true }).click();
    const recent = page.locator('[data-recent-open-actionable="true"] .recent-open').filter({ hasText: 'Coast.pdf' });
    await recent.waitFor();
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    await recent.waitFor();
    await shot('recent');
    await recent.click();
    await page.getByText('BAY', { exact: true }).first().waitFor({ state: 'attached' });
    await indicator.waitFor();
    await page.getByRole('button', { name: '4 / 6', exact: true }).first().waitFor();
    await shot('back');
    console.log('after reload', await indicator.innerText());
    if (!(await indicator.innerText()).trim().startsWith('4')) {
        throw new Error('Wrong page');
    }
} finally {
    await browser.close();
}
