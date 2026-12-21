/**
 * Captures Stable (Electron) screenshots on the hosted macOS 15 runner for C10 visual parity
 * alongside Next's `--visual` captures, using the same fixture and window size (1280x760).
 */
import { writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { delay } from 'es-toolkit/promise';
import { startElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';

const WIDTH = 1024;
const HEIGHT = 684;

async function waitForPageRendered(session: Awaited<ReturnType<typeof startElectronE2ESession>>) {
    await waitForFunctionInPage(
        session.page,
        () => {
            const canvas = document.querySelector<HTMLCanvasElement>(
                '.page_container--rendered[data-page="1"] canvas, [data-page="1"] canvas',
            );
            return Boolean(canvas && canvas.width > 0 && canvas.height > 0);
        },
        { timeout: 30_000 },
    );
}

async function clickControl(session: Awaited<ReturnType<typeof startElectronE2ESession>>, label: string, rootSelector = 'body') {
    const clicked = await evaluateInPage(
        session.page,
        (targetLabel: string, rootSel: string) => {
            const root = document.querySelector(rootSel) ?? document.body;
            const candidates = Array.from(root.querySelectorAll<HTMLElement>('button, [role="button"], [role="radio"], label'));
            const match = candidates.find((el) => {
                const aria = el.getAttribute('aria-label')?.trim();
                const title = el.getAttribute('title')?.trim();
                const text = el.textContent?.trim();
                const rect = el.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0 && (aria === targetLabel || title === targetLabel || text === targetLabel);
            });
            if (!match) {
                return false;
            }
            match.click();
            return true;
        },
        label,
        rootSelector,
    );
    if (!clicked) {
        throw new Error(`Could not find visible control '${label}' under '${rootSelector}' in Stable`);
    }
}

async function setSidebarOpen(session: Awaited<ReturnType<typeof startElectronE2ESession>>, wantOpen: boolean) {
    const isOpen = await evaluateInPage(session.page, () => {
        const el = document.querySelector<HTMLElement>('[data-testid="document-sidebar"]');
        if (!el) {
            return false;
        }
        const rect = el.getBoundingClientRect();
        return rect.width > 20 && rect.height > 20;
    });
    if (isOpen !== wantOpen) {
        await clickControl(session, 'Toggle Sidebar');
        await waitForFunctionInPage(
            session.page,
            (expected: boolean) => {
                const el = document.querySelector<HTMLElement>('[data-testid="document-sidebar"]');
                const visible = Boolean(el && el.getBoundingClientRect().width > 20);
                return visible === expected;
            },
            { timeout: 10_000 },
            wantOpen,
        );
    }
}

async function openSettings(session: Awaited<ReturnType<typeof startElectronE2ESession>>) {
    await clickControl(session, 'Settings');
    await waitForFunctionInPage(
        session.page,
        () => {
            const panel = document.querySelector<HTMLElement>('.settings-theme-options, fieldset.settings-section');
            return Boolean(panel && panel.getBoundingClientRect().height > 40);
        },
        { timeout: 10_000 },
    );
    await delay(350);
}

async function closeSettings(session: Awaited<ReturnType<typeof startElectronE2ESession>>) {
    const settingsWasDialog = await evaluateInPage(session.page, () => Boolean(document.querySelector('[role="dialog"]')));
    if (settingsWasDialog) {
        await session.page.keyboard.press('Escape');
    } else {
        await session.command('activateMenuItem', ['accelerator', 'CmdOrCtrl+W']);
    }
    await waitForFunctionInPage(session.page, () => !document.querySelector('.settings-theme-options'), { timeout: 10_000 });
    await delay(300);
}

async function captureReaderSurfaces(
    session: Awaited<ReturnType<typeof startElectronE2ESession>>,
    outDir: string,
    theme: 'light' | 'dark',
) {
    const shots: string[] = [];

    // 1. Reader with sidebar closed
    await setSidebarOpen(session, false);
    await delay(300);
    await session.page.screenshot({ path: join(outDir, `stable-${theme}-reader-no-sidebar.png`) });
    shots.push('reader-no-sidebar');

    // 2. Reader with sidebar open
    await setSidebarOpen(session, true);
    await delay(500);
    await session.page.screenshot({ path: join(outDir, `stable-${theme}-reader.png`) });
    shots.push('reader');

    // 3. Anchored menu (Split view popover in the title row)
    await clickControl(session, 'Split view');
    await waitForFunctionInPage(
        session.page,
        () => {
            const menu = document.querySelector<HTMLElement>('[role="menu"], .pane-split-menu, [data-reka-popper-content-wrapper]');
            return Boolean(menu && menu.getBoundingClientRect().height > 20);
        },
        { timeout: 10_000 },
    );
    await delay(250);
    await session.page.screenshot({ path: join(outDir, `stable-${theme}-menu.png`) });
    shots.push('menu');
    await session.page.keyboard.press('Escape');
    await delay(250);

    // 4. Dialog (Print dialog, matching Next's Print dialog)
    await clickControl(session, 'Print');
    await waitForFunctionInPage(
        session.page,
        () => {
            const dlg = document.querySelector<HTMLElement>('[role="dialog"]');
            return Boolean(dlg && dlg.getBoundingClientRect().height > 40);
        },
        { timeout: 10_000 },
    );
    await delay(300);
    await session.page.screenshot({ path: join(outDir, `stable-${theme}-dialog.png`) });
    shots.push('dialog');
    await session.page.keyboard.press('Escape');
    await delay(250);

    return shots;
}

async function captureStable() {
    const [fixtureArg, outArg] = process.argv.slice(2);
    if (!fixtureArg || !outArg) {
        throw new Error('Usage: capture-stable-c10.ts <fixture.pdf> <out-dir>');
    }
    const fixturePath = resolve(fixtureArg);
    const outDir = resolve(outArg);

    const session = await startElectronE2ESession(`c10-macos-stable-${process.pid}`, {
        initialOpenPaths: [fixturePath],
    });
    const manifest: Record<string, unknown> = {
        fixture: fixturePath,
        requestedSize: [WIDTH, HEIGHT],
        themes: {},
    };
    const themes: Record<string, unknown> = {};

    try {
        await session.command('windowResize', [WIDTH, HEIGHT]);
        await waitForPageRendered(session);
        await delay(400);

        // Light mode (default)
        await waitForFunctionInPage(session.page, () => document.documentElement.classList.contains('light'), { timeout: 10_000 });
        const lightMetrics = await evaluateInPage(session.page, () => ({
            innerWidth: window.innerWidth,
            innerHeight: window.innerHeight,
            devicePixelRatio: window.devicePixelRatio,
        }));
        const lightShots = await captureReaderSurfaces(session, outDir, 'light');
        await openSettings(session);
        await session.page.screenshot({ path: join(outDir, 'stable-light-settings.png') });
        lightShots.push('settings');
        themes.light = { metrics: lightMetrics, shots: lightShots };
        console.log(`PASS Stable macOS C10 visual captures (light): ${lightShots.join(', ')}`);

        // Switch to Dark inside Settings via the real theme control
        await clickControl(session, 'Dark', '.settings-theme-options');
        await waitForFunctionInPage(session.page, () => document.documentElement.classList.contains('dark'), { timeout: 10_000 });
        await delay(450);
        const darkMetrics = await evaluateInPage(session.page, () => ({
            innerWidth: window.innerWidth,
            innerHeight: window.innerHeight,
            devicePixelRatio: window.devicePixelRatio,
        }));
        await session.page.screenshot({ path: join(outDir, 'stable-dark-settings.png') });
        await closeSettings(session);
        const darkShots = await captureReaderSurfaces(session, outDir, 'dark');
        darkShots.push('settings');
        themes.dark = { metrics: darkMetrics, shots: darkShots };
        console.log(`PASS Stable macOS C10 visual captures (dark): ${darkShots.join(', ')}`);

        manifest.themes = themes;
        writeFileSync(join(outDir, 'stable-visual-manifest.json'), JSON.stringify(manifest, null, 2));
    } finally {
        await session.stop();
    }
}

await captureStable();
