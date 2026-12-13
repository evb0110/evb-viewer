import { createCanvas } from '@napi-rs/canvas';
import { expect, it } from 'vitest';
import { lifecycle } from './documentLifecycleTestHelpers';
import { waitForPixels } from './scanCleanupUiTestHelpers';

it('takes two mobile camera input pages through the real PDF engine into Scan Cleanup', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: { width: 412, height: 850 },
        hasTouch: true,
        isMobile: true,
        locale: 'en-US',
    });
    try {
        const page = await context.newPage();
        page.setDefaultTimeout(45_000);
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
        await page.locator('[data-camera-open]').click();
        const input = page.locator('input[data-camera-input]');
        expect(await input.getAttribute('capture')).toBe('environment');
        expect(await input.getAttribute('accept')).toBe('image/*');
        expect(await page.locator('video').count()).toBe(0);
        const canvas = createCanvas(768, 1024);
        const draw = canvas.getContext('2d');
        draw.fillStyle = 'white';
        draw.fillRect(0, 0, 768, 1024);
        draw.fillStyle = 'black';
        for (let pageIndex = 1; pageIndex <= 3; pageIndex++) {
            draw.fillRect(100, 100 * pageIndex, 500, 20);
            await input.setInputFiles({ name: 'image.png', mimeType: 'image/png', buffer: canvas.toBuffer('image/png') });
        }
        const pages = page.locator('[data-camera-page]');
        await pages.nth(1).getByRole('button').click();
        expect(await pages.count()).toBe(2);
        await page.locator('[data-camera-preview]').click();
        await waitForPixels(page, 1, 2);
    } finally {
        await context.close();
    }
});
