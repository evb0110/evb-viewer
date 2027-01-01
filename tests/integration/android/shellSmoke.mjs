import assert from 'node:assert/strict';
import { pathToFileURL } from 'node:url';
import { _android as android } from 'playwright';
import { runDocumentSmoke } from './documentSmoke.mjs';

const SHELL_SELECTOR = 'html[data-shell-runtime="browser"] .app-shell-root';

export async function waitForMountedShellPage(webview, initialPage, selector = SHELL_SELECTOR, timeoutMs = 60_000) {
    const context = initialPage.context();
    const deadline = Date.now() + timeoutMs;
    let webviewClosed = false;
    const onWebviewClose = () => {
        webviewClosed = true;
    };
    webview.once('close', onWebviewClose);
    let page = context.pages().findLast((candidate) => !candidate.isClosed()) ?? initialPage;
    try {
        while (true) {
            const remainingMs = deadline - Date.now();
            if (remainingMs <= 0) {
                throw new Error(`Timed out after ${timeoutMs}ms waiting for ${selector} in Android WebView`);
            }
            if (page.isClosed()) {
                if (webviewClosed) {
                    throw new Error('Android WebView closed while waiting for the browser shell');
                }
                const replacement = context.pages().findLast((candidate) => !candidate.isClosed());
                if (replacement) {
                    page = replacement;
                } else {
                    const closedRace = Promise.withResolvers();
                    const rejectOnClose = () => closedRace.reject(new Error('Android WebView closed while waiting for replacement page'));
                    webview.once('close', rejectOnClose);
                    const nextPagePromise = context.waitForEvent('page', { timeout: remainingMs });
                    nextPagePromise.catch(() => {});
                    try {
                        page = await Promise.race([nextPagePromise, closedRace.promise]);
                    } finally {
                        webview.off('close', rejectOnClose);
                    }
                }
                console.log('Android WebView relaunched during startup; switched to replacement page.');
                continue;
            }
            try {
                await page.waitForSelector(selector, { timeout: remainingMs });
                return page;
            } catch (error) {
                // Only recover when this specific WebView page closed while the app's DevTools
                // context stayed alive (e.g. an Activity relaunch). Live-page timeouts and
                // process crashes propagate immediately.
                if (page.isClosed() && !webviewClosed) {
                    continue;
                }
                throw error;
            }
        }
    } finally {
        webview.off('close', onWebviewClose);
    }
}

export async function attachAndroidWebViewPage(webview, serial, timeoutMs = 60_000) {
    // webView() bounds discovery only. Playwright's page() can keep polling
    // the old DevTools socket after the renderer has gone away.
    const target = `${serial} ${webview.pkg()} (pid ${webview.pid()})`;
    console.log(`Connecting to Android WebView: ${target}`);
    const failure = Promise.withResolvers();
    const closed = () => failure.reject(new Error(`Android WebView closed during attachment: ${target}`));
    const timer = setTimeout(
        () => failure.reject(new Error(`Android WebView attachment timed out after ${Math.round(timeoutMs / 1_000)}s: ${target}`)),
        timeoutMs,
    );
    webview.once('close', closed);
    const pagePromise = webview.page();
    pagePromise.catch(() => {});
    return Promise.race([pagePromise, failure.promise]).finally(() => {
        clearTimeout(timer);
        webview.off('close', closed);
    });
}

async function runShellSmoke() {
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
        const initialPage = await attachAndroidWebViewPage(webview, serial, 60_000);
        console.log('Android WebView connected; waiting for the browser shell.');
        const page = await waitForMountedShellPage(webview, initialPage, SHELL_SELECTOR, 60_000);
        assert.equal(
            await page.evaluate(() => getComputedStyle(document.documentElement).touchAction),
            'pan-x pan-y',
            'Android must allow scrolling without letting menu pinches magnify the WebView',
        );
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
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    await runShellSmoke();
}
