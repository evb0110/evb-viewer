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
        const camera = page.getByRole('dialog', { name: 'Scan pages', exact: true });
        await camera.waitFor();
        expect(await camera.boundingBox()).toMatchObject({ x: 0, y: 0, width: 412, height: 850 });
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
        await camera.waitFor({ state: 'hidden' });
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
        expect((await pages.first().getByRole('button').boundingBox())!.height).toBeGreaterThanOrEqual(48);
        await pages.nth(1).getByRole('button').click();
        expect(await pages.count()).toBe(2);
        await page.locator('[data-camera-preview]').click();
        await waitForPixels(page, 1, 2);
    } finally {
        await context.close();
    }
});

it('keeps compact Start, Settings and the combine queue reachable with Back', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: { width: 360, height: 786 },
        hasTouch: true,
        isMobile: true,
        locale: 'en-US',
    });
    try {
        const page = await context.newPage();
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
        await page.getByRole('button', { name: 'Menu', exact: true }).tap();
        await page.getByRole('menuitem', { name: 'Settings', exact: true }).tap();
        const settings = page.getByRole('heading', { name: 'Settings', level: 1, exact: true });
        await settings.waitFor();
        expect(await page.getByRole('main').count()).toBe(1);
        const scale = page.getByRole('radiogroup', { name: 'Interface Size', exact: true });
        const choices = scale.getByRole('radio');
        expect(await choices.count()).toBe(5);
        const boxes = await choices.evaluateAll((nodes) =>
            nodes.map((node) => node.closest('[data-slot=item]')!.getBoundingClientRect().toJSON()),
        );
        for (const box of boxes) {
            expect(box.height).toBeGreaterThanOrEqual(48);
        }
        expect(boxes[1]!.top).toBeGreaterThanOrEqual(boxes[0]!.bottom - 1);
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
        await page.getByRole('button', { name: 'Menu', exact: true }).tap();
        await page.getByRole('menuitem', { name: /^Combine Files/u }).tap();
        const input = page.locator('[data-combine-drop-zone] input[type=file]');
        const canvas = createCanvas(20, 20);
        const image = canvas.toBuffer('image/png');
        await input.setInputFiles([
            { name: 'one.png', mimeType: 'image/png', buffer: image },
            { name: 'two.png', mimeType: 'image/png', buffer: image },
        ]);
        const list = page.locator('.combine-file-list');
        await expect.poll(() => list.locator('[data-combine-row]').count()).toBe(2);
        for (const button of await page.locator('[data-combine-page] button:visible:not([role=switch])').all()) {
            const box = await button.boundingBox();
            expect(box!.height).toBeGreaterThanOrEqual(48);
            expect(box!.width).toBeGreaterThanOrEqual(48);
        }
        expect(await list.evaluate((element) => getComputedStyle(element).overflowY)).toBe('auto');
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
        await page.getByRole('button', { name: 'Open File', exact: true }).first().waitFor();
    } finally {
        await context.close();
    }
});
