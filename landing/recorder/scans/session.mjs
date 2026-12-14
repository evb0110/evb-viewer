import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';

export const filmScale = 4;
export const fixture = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
export const hash = async (name) =>
    createHash('sha256')
        .update(await readFile(name))
        .digest('hex');
export const button = (p, name) => p.getByRole('button', { name, exact: true }).last();
export const label = (p, name) => p.getByText(name, { exact: true }).last();

export async function openScan(browser, mode, locale, src = fixture) {
    const phone = mode === 'phone';
    const viewport = phone ? { width: 360, height: 640 } : { width: mode === 'wide' ? 1440 : 1056, height: 762 };
    const p = await browser.newPage({
        viewport,
        deviceScaleFactor: mode === 'wide' ? 2 : filmScale,
        locale,
        hasTouch: phone,
        isMobile: phone,
        colorScheme: 'light',
    });
    const action = async (target) => (phone ? target.tap() : target.click());
    p.setDefaultTimeout(18000);
    await p.addInitScript(() => {
        Reflect.set(window, 'showOpenFilePicker', undefined);
        Reflect.set(window, 'showSaveFilePicker', undefined);
    });
    await p.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded', timeout: 45000 });
    await p.waitForFunction(() => Reflect.get(window, '__appReady') === true, null, { timeout: 45000 });
    const choose = p.waitForEvent('filechooser');
    await action(button(p, locale === 'ru' ? 'Открыть файл' : 'Open File'));
    await (await choose).setFiles(src);
    await p.locator('.page_container--rendered canvas').first().waitFor();
    const dismiss = button(
        p,
        locale === 'ru' ? 'Скрыть подсказку об установке настольного приложения' : 'Dismiss install desktop app hint',
    );
    if (await dismiss.isVisible()) {
        await dismiss.click();
    }
    await p.evaluate(() => document.fonts.ready);
    await p.waitForTimeout(650);
    return { p, action, viewport };
}

export async function session(p, dir) {
    await mkdir(dir, { recursive: true });
    const shots = {};
    const capture = async (name, target = null, extra = {}) => {
        const box = target ? await target.boundingBox() : null;
        const file = name + '.png';
        await p.screenshot({ path: dir + '/' + file, scale: 'device' });
        const focus = box ? [box.x, box.y, box.width, box.height].map(Math.round) : null;
        shots[name] = { file, focus, ...extra };
        console.log(dir, name, focus);
        await writeFile(dir + '/shots.json', JSON.stringify(shots, null, 2));
    };
    return capture;
}

export async function swipe(p, record = null, start = 576, distance = 360) {
    const c = await p.context().newCDPSession(p);
    const move = (type, y) =>
        c.send('Input.dispatchTouchEvent', {
            type,
            touchPoints: type === 'touchEnd' ? [] : [{ x: 190, y, id: 1, radiusX: 4, radiusY: 4, force: 0.75 }],
        });
    try {
        const n = record ? 16 : 12;
        for (let i = 0; i <= n; i++) {
            const y = start - Math.round((distance * i) / n);
            await move(i ? 'touchMove' : 'touchStart', y);
            if (record) {
                await record(i, [190, y]);
            } else {
                await p.waitForTimeout(17);
            }
        }
        if (record) {
            await p.waitForTimeout(175);
        }
        await move('touchEnd', start - distance);
        await p.waitForTimeout(350);
    } finally {
        await c.detach();
    }
}

export async function verifyEnds(browser, mode, locale, src, dir, prefix) {
    const { p, viewport } = await openScan(browser, mode, locale, src);
    try {
        const shot = await session(p, dir + '/' + prefix);
        const visible = (n) => p.locator('.page_container--rendered[data-page="' + n + '"] canvas').first();
        await visible(1).waitFor();
        await shot('first');
        if (mode === 'phone') {
            for (let i = 0; i < 5; i++) {
                await swipe(p);
            }
        } else {
            await p.mouse.move(viewport.width / 2, viewport.height / 2);
            await p.mouse.wheel(0, 10000);
        }
        await visible(4).waitFor();
        await p.waitForTimeout(800);
        const box = await visible(4).boundingBox();
        assert(box.y < viewport.height && box.y + box.height > 0, 'last page not visible');
        await shot('last');
    } finally {
        await p.close();
    }
}
