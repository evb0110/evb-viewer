// Record only the Android build's actual in-app controls. The isolated transport
// can open our local fixture, but cannot issue an update or share a file.
import assert from 'node:assert/strict';
import { mkdir, stat, writeFile } from 'node:fs/promises';
import { join, resolve, sep } from 'node:path';
import { chromium } from 'playwright';
import { bounds, center } from '../reading/walkthrough.mjs';

const root = resolve(process.env.ANDROID_PUBLIC || 'android/app/src/main/assets/public');
const source = resolve('.devkit/extract-pages/Atlas.pdf');
const origin = 'https://localhost';
const viewport = { width: 360, height: 640 };

function localShell(size) {
    const methods = [
        'pickDocuments',
        'takeDocumentIntent',
        'takeDocumentNotice',
        'getUpdateChannel',
        'getUpdateState',
        'markBundleHealthy',
    ];
    window.androidBridge = Object.freeze({});
    window.Capacitor = {
        PluginHeaders: [
            {
                name: 'EvbShell',
                methods: [
                    ...methods.map((name) => ({ name, rtype: 'promise' })),
                    { name: 'addListener', rtype: 'callback' },
                    { name: 'removeListener', rtype: 'callback' },
                ],
            },
        ],
        async nativeCallback(plugin, method) {
            if (plugin === 'EvbShell' && method === 'addListener') {
                return '1';
            }
            if (plugin === 'EvbShell' && method === 'removeListener') {
                return;
            }
            throw new Error('Unexpected listener: ' + method);
        },
        async nativePromise(plugin, method) {
            if (plugin !== 'EvbShell') {
                throw new Error('Unexpected plugin: ' + plugin);
            }
            switch (method) {
                case 'pickDocuments':
                    return { files: [{ id: 'atlas', name: 'Atlas.pdf', mime: 'application/pdf', size, persisted: false, modified: 0 }] };
                case 'takeDocumentIntent':
                    return { files: [] };
                case 'takeDocumentNotice':
                case 'markBundleHealthy':
                    return {};
                case 'getUpdateChannel':
                    return { supported: true, channel: 'stable', buildChannel: 'stable' };
                case 'getUpdateState':
                    return { phase: 'idle', origin: 'auto', version: null, percent: null, message: null, requestedHere: false };
                default:
                    throw new Error('Unexpected shell action: ' + method);
            }
        },
    };
}

async function record(browser, slug, lang) {
    const t = (en, ru) => (lang === 'ru' ? ru : en);
    const dir = join('.devkit/tutorials', slug, 'android', lang);
    await mkdir(dir, { recursive: true });
    const context = await browser.newContext({
        viewport,
        screen: viewport,
        deviceScaleFactor: 4,
        isMobile: true,
        hasTouch: true,
        locale: lang,
        colorScheme: 'light',
        serviceWorkers: 'block',
        reducedMotion: 'reduce',
        userAgent:
            'Mozilla/5.0 (Linux; Android 15; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/133.0.0.0 Mobile Safari/537.36',
    });
    try {
        await context.route('**/*', async (route) => {
            const url = new URL(route.request().url());
            if (url.origin !== origin) {
                return route.abort('blockedbyclient');
            }
            if (url.pathname === '/_evb/saf/atlas') {
                return route.fulfill({ path: source, contentType: 'application/pdf' });
            }
            const path = resolve(root, url.pathname === '/' ? 'index.html' : '.' + decodeURIComponent(url.pathname));
            if (
                !path.startsWith(root + sep) ||
                !(await stat(path).then(
                    (s) => s.isFile(),
                    () => false,
                ))
            ) {
                return route.fulfill({ status: 404 });
            }
            return route.fulfill({ path });
        });
        await context.addCookies([{ name: 'i18n_redirected', value: lang, url: origin }]);
        await context.addInitScript(localShell, (await stat(source)).size);
        const page = await context.newPage();
        page.setDefaultTimeout(12000);
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        await page.goto(origin + '/', { waitUntil: 'domcontentloaded' });
        await page.locator('.start-open-panel').waitFor();
        await page.locator('.open-panel-cta').tap();
        await page.locator('.editor-pane.is-active .page_container[data-page="1"][data-page-visual="ready"]:visible').first().waitFor();
        await page.evaluate(() => document.fonts.ready);
        await page.waitForTimeout(850);
        const story = { slug, view: 'android', lang, ...viewport, steps: [] };
        const step = (id) => story.steps.push({ id, shots: [] });
        let index = 0;
        const shot = async (seconds, target, detail, click = true) => {
            await page.waitForTimeout(220);
            const file = String(++index).padStart(2, '0') + '.png';
            // Do not present the source checkout's internal build identifier
            // as a public release. Leave the section and its controls in place.
            const style = '.settings-section:has(.settings-updates-actions) > .settings-field-hint { visibility: hidden }';
            await page.screenshot({ path: join(dir, file), scale: 'device', style, caret: 'hide' });
            const focus = target && (await bounds(target));
            if (focus) {
                const [x, y, w, h] = focus;
                assert(x >= 0 && y >= 0 && x + w <= viewport.width && y + h <= viewport.height);
                assert(x >= detail[0] && y >= detail[1] && x + w <= detail[0] + detail[2] && y + h <= detail[1] + detail[3]);
            }
            story.steps.at(-1).shots.push({ file, seconds, detail, ...(focus ? { focus, click, pointer: center(focus) } : {}) });
        };
        const button = (name) => page.getByRole('button', { name, exact: true });
        const item = (name) => page.getByRole('menuitem', { name, exact: true });
        if (slug === 'android-updates') {
            const menu = button(t('Menu', 'Меню'));
            const updates = item(t('Updates', 'Обновления'));
            const check = button(t('Check for Updates', 'Проверить обновления'));
            step('menu');
            await shot(1.5);
            await shot(3.1, menu, [0, 0, 200, 70]);
            await menu.tap();
            await updates.waitFor();
            step('updates');
            await shot(1.1);
            await shot(3.3, updates, [0, 54, 360, 126]);
            await updates.tap();
            await check.waitFor();
            step('check');
            await shot(1.5);
            const [, top] = await bounds(check);
            await shot(4.2, check, [0, top - 13, 280, 70], false);
            await shot(4.5);
        } else {
            const more = button(t('More tools', 'Ещё'));
            const field = page.getByRole('textbox', { name: t('Search tools', 'Поиск команд'), exact: true });
            const term = t('Share PDF', 'Поделиться PDF');
            step('more-tools');
            await shot(1.5);
            await shot(3.1, more, [146, 0, 214, 76]);
            await more.tap();
            await field.waitFor();
            step('search');
            await shot(1.3);
            await shot(2.6, field, [0, 43, 360, 82]);
            await field.tap();
            for (const part of [term.slice(0, 2), term.slice(2, -4), term.slice(-4)]) {
                await page.keyboard.insertText(part);
                await shot(0.65);
            }
            assert.equal(await field.inputValue(), term);
            const result = page.getByRole('menuitem', { name: term });
            await result.waitFor();

            step('share');
            await shot(3.8, result, [0, 48, 360, 140], false);
            await shot(3.4);
        }
        assert.deepEqual(errors, []);
        await writeFile(join(dir, 'story.json'), JSON.stringify(story, null, 2) + '\n');
        console.log(
            slug,
            lang,
            index,
            story.steps.map((s) => s.id),
        );
    } finally {
        await context.close();
    }
}
const browser = await chromium.launch({ channel: process.env.CHROME_CHANNEL || 'chrome', executablePath: process.env.CHROME_EXECUTABLE });
try {
    for (const lang of ['en', 'ru']) {
        for (const slug of ['android-updates', 'android-share-pdf']) {
            await record(browser, slug, lang);
        }
    }
} finally {
    await browser.close();
}
