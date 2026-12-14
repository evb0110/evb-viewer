import { startOwnedPackagedProcess } from './runPackagedAutomation';
import { waitForPackagedCdpEndpoint, waitForPackagedRendererPage } from './waitForPackagedCdpEndpoint';
import { findFreePort } from '../electron-run/electronRunProcessTree';
import { openPdfInApp, waitForPdfLoaded, waitForViewerInteractive } from '../../tests/e2e/electron/helpers/viewerCore';
import { installPageEvaluationShims } from '../../tests/e2e/electron/helpers/pageRuntime';
import { mkdtemp, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import puppeteer, { type Browser } from 'puppeteer-core';
const executablePath = process.env.VIEWER_EXECUTABLE;
if (!executablePath || process.platform !== 'darwin') {
    throw new Error('Set VIEWER_EXECUTABLE to a macOS EVB Viewer binary.');
}
const workDirectory = await mkdtemp(path.join(tmpdir(), 'nav-snippet-'));
const port = await findFreePort();
const own = await startOwnedPackagedProcess({
    executablePath,
    workDirectory,
    sessionName: 'tutorial-clipboard-proof',
    args: ['-AppleShowScrollBars', 'Always', '--remote-debugging-port=' + port],
    env: { ...process.env, EVB_ENABLE_RENDERER_FILE_OPEN_HELPER: '1', EVB_AUTOMATION_HIDE_WINDOW: '1' },
    stdio: 'ignore',
});
let browser: Browser | undefined;
try {
    const browserWSEndpoint = await waitForPackagedCdpEndpoint(port, 35000, 'Packaged Electron');
    browser = await puppeteer.connect({ browserWSEndpoint, defaultViewport: null });
    const page = await waitForPackagedRendererPage(browser, 35000, 'Packaged Electron');
    await installPageEvaluationShims(page);
    await openPdfInApp(page, path.resolve('.devkit/extract-pages/Atlas.pdf'), 30000);
    await waitForPdfLoaded(page, 30000);
    await waitForViewerInteractive(page, 25000);
    // Inspect the actual PNG produced by the app without overwriting the OS clipboard.
    const captured = await page.evaluateHandle(() => {
        const state: { bytes: number[] } = { bytes: [] };
        Object.defineProperty(navigator.clipboard, 'write', {
            value: async ([item]: ClipboardItem[]) => {
                if (!item) {
                    throw new Error('No selected image in clipboard write');
                }
                const png = await item.getType('image/png');
                state.bytes = Array.from(new Uint8Array(await png.arrayBuffer()));
            },
        });
        return state;
    });
    // Keep the whole toolbar and document, excluding only the local file path in the status bar.
    const viewport = await page.evaluate(() => [innerWidth, innerHeight, devicePixelRatio].join(':'));
    if (viewport !== '900:668:2') {
        throw new Error('Expected the calibrated 900 × 668 window at 2×');
    }
    const shot = async (name: string, wait = 430) => {
        await delay(wait);
        await page.screenshot({
            path: '.devkit/conversions/native-' + name + '.png',
            captureBeyondViewport: false,
            clip: { x: 0, y: 0, width: 900, height: 635 },
        });
    };
    console.log('viewport', await page.evaluate(() => [innerWidth, innerHeight, devicePixelRatio]));
    await shot('start');
    const more = await page.waitForSelector('button[aria-label="More tools"]', { visible: true, timeout: 6000 });
    if (!more) {
        throw new Error('Missing more control');
    }
    await more.hover();
    await shot('more');
    await more.click();
    const capture = await page.waitForSelector('::-p-text(Screenshot)', { visible: true, timeout: 6000 });
    if (!capture) {
        throw new Error('Missing capture control');
    }
    console.log('tool', await capture.boundingBox());
    await capture.hover();
    await shot('tool');
    await capture.click();
    await page.waitForSelector('.snip-overlay.is-active', { visible: true });
    const area = await page.$eval('.page_container[data-page="1"]', (n) => n.getBoundingClientRect().toJSON());
    console.log('bounds', area);
    const x = area.x + area.width * 0.45;
    const y = area.y + area.height * 0.15;
    await page.mouse.move(x, y);
    await shot('aim');
    await page.mouse.down();
    for (let i = 1; i <= 12; i++) {
        await page.mouse.move(x + (area.width * 0.39 * i) / 12, y + (area.height * 0.74 * i) / 12, { steps: 2 });
        await shot('drag' + i, 45);
    }
    await page.mouse.up();
    const confirm = await page.waitForSelector('::-p-aria([name="Capture and copy"][role="button"])', { visible: true, timeout: 6000 });
    if (!confirm) {
        throw new Error('Missing confirm control');
    }
    console.log('confirm', await confirm.boundingBox());
    await confirm.hover();
    await shot('accept');
    await confirm.click();
    await page.waitForFunction((state) => state.bytes.length > 0, { timeout: 12000 }, captured);

    await page.waitForSelector('::-p-text(Copied)', { visible: true, timeout: 1400 });
    await shot('copied', 120);
    const png = Buffer.from(await captured.evaluate((state) => state.bytes));
    await writeFile('.devkit/conversions/native-result.png', png);
    console.log('PASS', png.length, png.readUInt32BE(16), png.readUInt32BE(20));
} finally {
    try {
        await browser?.disconnect();
    } finally {
        await own.stop();
    }
}
