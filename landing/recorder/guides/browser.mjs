import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { tsImport } from 'tsx/esm/api';
import { formatTranslationLeaf, getNestedTranslationLeaf } from '../../../packages/i18n-core/messageFormat.ts';

export const VIEWER_ORIGIN = process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/';

const messageCache = new Map();

export async function loadAppMessages(locale = 'en') {
    const file = locale === 'pt-BR' ? 'ptBr' : locale;
    if (!messageCache.has(file)) {
        const mod = await tsImport(`../../../packages/i18n-app/messages/${file}.ts`, import.meta.url);
        messageCache.set(file, mod.default);
    }
    return messageCache.get(file);
}

export async function createAppTranslator(locale = 'en') {
    const messages = await loadAppMessages(locale);
    return (key, params) => {
        const leaf = getNestedTranslationLeaf(messages, key);
        if (leaf === null) {
            throw new Error(`Unknown i18n-app key for ${locale}: ${key}`);
        }
        return formatTranslationLeaf(leaf, params, locale);
    };
}

export function launchChrome(options = {}) {
    return chromium.launch({
        channel: process.env.CHROME_CHANNEL || 'chrome',
        executablePath: process.env.CHROME_EXECUTABLE,
        ...options,
    });
}

export const roundBox = ({ x, y, width, height }) => [x, y, width, height].map(Math.round);

export const center = ([x, y, w, h]) => [Math.round(x + w / 2), Math.round(y + h / 2)];

export async function bounds(locator) {
    const rect = await locator.boundingBox();
    if (!rect) {
        throw new Error('Missing control: ' + locator);
    }
    return roundBox(rect);
}

export function frameDetail([x, y, w, h], viewport, cw = 268, ch = 116) {
    return [
        Math.max(0, Math.min(viewport.width - cw, Math.round(x + (w - cw) / 2))),
        Math.max(0, Math.min(viewport.height - ch, Math.round(y + (h - ch) / 2))),
        cw,
        ch,
    ];
}

export async function fileSha256(filePath) {
    return createHash('sha256')
        .update(await readFile(filePath))
        .digest('hex');
}

export async function dismissInstallHint(page, t) {
    const dismiss = page.getByRole('button', { name: t('webApp.dismissInstallDesktop'), exact: true }).first();
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
}

export async function chooseFiles(page, trigger, files, phone = false) {
    const chooser = page.waitForEvent('filechooser');
    await (phone ? trigger.tap() : trigger.click());
    await (await chooser).setFiles(files);
}

export async function openViewerPage(
    browser,
    {
        viewport,
        locale = 'en',
        scale = 4,
        phone = false,
        timeout = 15000,
        gotoTimeout = 45000,
        readyTimeout = 30000,
        initScript,
        dismissInstall = false,
    },
) {
    const page = await browser.newPage({
        locale,
        viewport,
        deviceScaleFactor: scale,
        isMobile: phone,
        hasTouch: phone,
        colorScheme: 'light',
    });
    page.setDefaultTimeout(timeout);
    await page.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    if (initScript) {
        await page.addInitScript(initScript);
    }
    await page.goto(VIEWER_ORIGIN, { waitUntil: 'domcontentloaded', timeout: gotoTimeout });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true, null, { timeout: readyTimeout });
    if (dismissInstall) {
        await dismissInstallHint(page, await createAppTranslator(locale));
    }
    return page;
}

export async function touchDrag(page, points, { onStep, endDelay = 0, settleDelay = 0, pointOptions = {} } = {}) {
    const session = await page.context().newCDPSession(page);
    const dispatch = (type, pt) =>
        session.send('Input.dispatchTouchEvent', {
            type,
            touchPoints: pt ? [{ x: pt[0], y: pt[1], ...pointOptions }] : [],
        });
    try {
        for (let i = 0; i < points.length; i++) {
            await dispatch(i === 0 ? 'touchStart' : 'touchMove', points[i]);
            if (onStep) {
                await onStep(i, points[i]);
            }
        }
        if (endDelay) {
            await page.waitForTimeout(endDelay);
        }
        await dispatch('touchEnd');
        if (settleDelay) {
            await page.waitForTimeout(settleDelay);
        }
    } finally {
        await session.detach();
    }
}
