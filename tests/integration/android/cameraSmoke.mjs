// Run against an isolated AOSP AVD started with -camera-back virtualscene.
// Grant CAMERA on the test APK in that AVD before invoking this script.
import assert from 'node:assert/strict';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { _android as android } from 'playwright';
import { attachAndroidWebViewPage } from './shellSmoke.mjs';

/** @param {import('playwright').Page} page */
export async function captureDocumentPages(page) {
    page.setDefaultTimeout(45_000);
    await page.locator('[data-camera-open]').click();
    const button = page.locator('[data-camera-start]');
    await button.click();
    const video = page.locator('[role=dialog] video');
    await video.waitFor();
    await page.waitForFunction(() => {
        const preview = document.querySelector('[role=dialog] video');
        return preview instanceof HTMLVideoElement && preview.videoWidth > 0;
    });
    const track = await video.evaluateHandle((element) => {
        if (element instanceof HTMLVideoElement && element.srcObject instanceof MediaStream) {
            return element.srcObject.getVideoTracks()[0];
        }
        throw new Error('No camera track');
    });
    const pages = page.locator('[data-camera-page] img');
    await button.click();
    await pages.first().waitFor();
    await button.click();
    await pages.nth(1).waitFor();
    const sizes = await pages.evaluateAll(async (images) =>
        Promise.all(
            images.map(async (image) => {
                if (!(image instanceof HTMLImageElement)) {
                    throw new Error('Missing captured page image');
                }
                await image.decode();
                return [image.naturalWidth, image.naturalHeight];
            }),
        ),
    );
    assert.equal(sizes.length, 2);
    await page.locator('[data-camera-preview]').click();
    assert.equal(await track.evaluate((camera) => camera?.readyState), 'ended');
    await page.waitForFunction(
        () => {
            const image = document.querySelector('.cleaned-outputs img.preview-pixel:not(.is-outgoing):not(.is-incoming)');
            // WebView can decode the image before the loading overlay clears.
            return (
                image instanceof HTMLImageElement &&
                image.complete &&
                image.naturalWidth > 0 &&
                image.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) &&
                !document.querySelector('.preview-empty-layer')
            );
        },
        undefined,
        { timeout: 90_000 },
    );
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    return sizes;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
    const serial = process.env.EVB_ANDROID_SERIAL;
    assert.ok(serial && /^emulator-\d+$/u.test(serial), 'Select a virtual-scene emulator via EVB_ANDROID_SERIAL');
    const devices = await android.devices();
    try {
        const emulator = devices.find((candidate) => candidate.serial() === serial);
        assert.ok(emulator, 'Camera emulator was not found');
        const webview = await emulator.webView({ pkg: 'com.evbviewer.app' }, { timeout: 90_000 });
        const page = await attachAndroidWebViewPage(webview, serial, 60_000);
        assert.equal(new URL(page.url()).origin, 'https://localhost');
        console.log('Virtual camera pages previewed in Scan Cleanup:', await captureDocumentPages(page));
    } finally {
        await Promise.all(devices.map((device) => device.close()));
    }
}
