/** Drive the installed client on a disposable account, including its real
 * profile and updater. Never enable the unpackaged Electron test bridge. */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';
import puppeteer, { type Browser, type Page } from 'puppeteer-core';
import * as v from 'valibot';
import { appUpdateStatusSchema, updateChannelStateSchema } from '@contracts/updatesPlatformFeature';
import { findFreePort } from '@scripts/electron-run/electronRunProcessTree';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { installPageEvaluationShims } from '@tests/e2e/electron/helpers/pageRuntime';
import { startCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { waitForPdfLoaded, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';
import { waitForPackagedCdpEndpoint } from '../waitForPackagedCdpEndpoint';
import { excludedRendererPreferences, fingerprint, waitForComposition } from './installedProfile';
import type { TInstalledReader } from './installedReader';

async function viewer(browser: Browser, reader: TInstalledReader, initial: string) {
    const target = await browser.waitForTarget((entry) => entry.type() === 'page' && entry.url().startsWith('evb-viewer://app/'), {
        timeout: 60_000,
    });
    const page = await target.page();
    assert.ok(page);
    await installPageEvaluationShims(page);
    // bootSingleInstance ignores cold argv on packaged macOS. Send the real
    // open-file event once the installed app owns the debugging session.
    if (process.platform === 'darwin') {
        await reader.openFile(initial);
    }
    await waitForPdfLoaded(page, 60_000);
    await waitForViewerInteractive(page, 30_000);
    return page;
}

export async function withInstalledElectron<T>(
    reader: TInstalledReader,
    initial: string,
    run: (page: Page, quit: () => Promise<void>) => Promise<T>,
) {
    assert.equal(process.env.EVB_AUTOMATION_USER_DATA_DIR, undefined);
    const port = await findFreePort();
    const child = spawn(
        reader.executable,
        ['--remote-debugging-address=127.0.0.1', '--remote-debugging-port=' + port, ...(process.platform === 'darwin' ? [] : [initial])],
        { stdio: 'ignore' },
    );
    const stop = new AbortController();
    const exited = once(child, 'exit').finally(() => stop.abort(new Error('Installed predecessor exited')));
    let browser: Browser | undefined;
    try {
        const browserWSEndpoint = await Promise.race([
            waitForPackagedCdpEndpoint(port, 60_000, 'Installed predecessor', stop.signal),
            exited.then(() => {
                throw new Error('Installed predecessor exited before opening the PDF');
            }),
        ]);
        browser = await puppeteer.connect({ browserWSEndpoint, defaultViewport: null });
        const quit = async () => {
            const [code, signal] = await Promise.race([
                exited,
                delay(90_000, null, { ref: false }).then(() => {
                    throw new Error('Installed predecessor held the update instead of exiting');
                }),
            ]);
            assert.equal(signal, null);
            assert.equal(code, 0);
        };
        return await run(await viewer(browser, reader, initial), quit);
    } finally {
        await browser?.disconnect();
        // An update may already have retired this process. Otherwise this
        // is the crash under test, never a close that could settle the note.
        if (child.exitCode === null && child.signalCode === null && child.pid) {
            child.kill('SIGKILL');
            await Promise.race([
                exited,
                delay(10_000, null, { ref: false }).then(() => {
                    throw new Error('The owned Electron process did not exit');
                }),
            ]);
        }
    }
}

// Use only the production preload contract. The renderer cannot supply a
// download URL, stage an installer or set the current version in this test.
async function request(page: Page, method: 'check' | 'download' | 'install') {
    const result = await page.evaluate((action) => {
        const client: IE2EWindow = window;
        return client.electronAPI?.updates[action]();
    }, method);
    assert.equal(result?.started, true, 'Packaged updater refused ' + method);
}

async function waitForPhase(page: Page, phase: 'available' | 'downloaded', version: string) {
    const deadline = Date.now() + 120_000;
    let previous;
    while (Date.now() < deadline) {
        const state = v.parse(
            appUpdateStatusSchema,
            await page.evaluate(() => {
                const client: IE2EWindow = window;
                return client.electronAPI?.updates.getState();
            }),
        );
        if (previous !== state.phase) {
            console.log('Installed Electron', state.phase, state.version, state.reason ?? '');
            previous = state.phase;
        }
        if (state.phase === phase) {
            assert.equal(state.version, version);
            return;
        }
        if (state.phase === 'unsupported' || state.phase === 'error' || state.phase === 'no-update') {
            throw new Error('Unexpected installed update status: ' + state.phase + ' ' + (state.reason ?? ''));
        }
        await delay(250);
    }
    throw new Error('Installed Electron did not reach ' + phase);
}

export async function downloadCandidate(page: Page, version: string) {
    const channel = v.parse(
        updateChannelStateSchema,
        await page.evaluate(() => {
            const client: IE2EWindow = window;
            return client.electronAPI?.updates.getChannel();
        }),
    );
    assert.deepEqual(channel, { supported: true, channel: 'nightly', buildChannel: 'nightly' });
    await request(page, 'check');
    await waitForPhase(page, 'available', version);
    await request(page, 'download');
    await waitForPhase(page, 'downloaded', version);
}

export async function installCandidate(page: Page, quit: () => Promise<void>) {
    await request(page, 'install');
    await quit();
}

export async function setRendererPreferences(page: Page) {
    const instanceId = 'private-rehearsal';
    const model = 'offline-test';
    const preferences = [
        JSON.stringify({ instanceId, model, effort: 'medium', speedMode: 'standard' }),
        JSON.stringify({ provider: 'codex', model: 'old-test' }),
        JSON.stringify([JSON.stringify([instanceId, model])]),
    ];
    const stored = await page.evaluate(
        (keys, values) => {
            keys.forEach((key, index) => localStorage.setItem(key, values[index]!));
            return keys.map((key) => localStorage.getItem(key));
        },
        excludedRendererPreferences,
        preferences,
    );
    assert.deepEqual(stored, preferences);
}

export async function typeComposition(page: Page, profile: string, source: string, text: string) {
    const before = await fingerprint(source);
    const editor = await startCanonicalTextBoxWithPointer(page, text, { x: 0.4, y: 0.3 });
    const stored = await waitForComposition(profile, source, text);
    assert.equal(await fingerprint(source), before);
    assert.equal(await page.evaluate((selector) => document.activeElement === document.querySelector(selector), editor), true);
    return stored;
}
