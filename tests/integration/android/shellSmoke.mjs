import assert from 'node:assert/strict';
import { _android as android } from 'playwright';
import { runDocumentSmoke } from './documentSmoke.mjs';

const packageName = 'com.evbviewer.app';
const serial = process.env.EVB_ANDROID_SERIAL;
assert.ok(serial, 'EVB_ANDROID_SERIAL is required to avoid connecting to another Android device');
const devices = await android.devices();
const device = devices.find((candidate) => candidate.serial() === serial);
if (!device) {
    await Promise.all(devices.map((candidate) => candidate.close()));
    throw new Error(`Android emulator ${serial} was not found`);
}
try {
    const webview = await device.webView({ pkg: packageName }, { timeout: 90_000 });
    // webView() bounds discovery only. Playwright's page() can keep polling
    // the old DevTools socket after the renderer has gone away.
    const target = `${serial} ${webview.pkg()} (pid ${webview.pid()})`;
    console.log(`Connecting to Android WebView: ${target}`);
    const failure = Promise.withResolvers();
    const closed = () => failure.reject(new Error(`Android WebView closed during attachment: ${target}`));
    const timer = setTimeout(() => failure.reject(new Error(`Android WebView attachment timed out after 60s: ${target}`)), 60_000);
    webview.once('close', closed);
    const page = await Promise.race([webview.page(), failure.promise]).finally(() => {
        clearTimeout(timer);
        webview.off('close', closed);
    });
    console.log('Android WebView connected; waiting for the browser shell.');
    await page.waitForSelector('html[data-shell-runtime="browser"] .app-shell-root', { timeout: 60_000 });
    const state = await page.evaluate(async () => {
        const directory = await navigator.storage.getDirectory();
        const handle = await directory.getFileHandle('android-smoke-opfs', { create: true });
        const stream = await handle.createWritable();
        await stream.write('android-offline-opfs-ok');
        await stream.close();
        const content = await (await handle.getFile()).text();
        await directory.removeEntry(handle.name);
        return { origin: location.origin, path: location.pathname, content };
    });
    assert.deepEqual(state, { origin: 'https://localhost', path: '/', content: 'android-offline-opfs-ok' });
    console.log('Android APK mounted the browser shell on the pinned origin and round-tripped OPFS data.');
    await runDocumentSmoke(page, serial);
} finally {
    await Promise.all(devices.map((candidate) => candidate.close()));
}
