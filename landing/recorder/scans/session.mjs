import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import {
    chooseFiles,
    createAppTranslator,
    dismissInstallHint,
    fileSha256,
    openViewerPage,
    roundBox,
    touchDrag,
} from '../guides/browser.mjs';

export const filmScale = 4;
export const fixture = 'landing/recorder/documents/noldeke-1880-raw-scan.pdf';
export const hash = fileSha256;
export const button = (p, name) => p.getByRole('button', { name, exact: true }).last();
export const label = (p, name) => p.getByText(name, { exact: true }).last();

export async function openScan(browser, mode, locale, src = fixture) {
    const phone = mode === 'phone';
    const viewport = phone ? { width: 360, height: 640 } : { width: mode === 'wide' ? 1440 : 1056, height: 762 };
    const t = await createAppTranslator(locale);
    const p = await openViewerPage(browser, {
        viewport,
        locale,
        scale: mode === 'wide' ? 2 : filmScale,
        phone,
        timeout: 18000,
        readyTimeout: 45000,
    });
    const action = async (target) => (phone ? target.tap() : target.click());
    await chooseFiles(p, button(p, t('toolbar.openPdf')), src, phone);
    await p.locator('.page_container--rendered canvas').first().waitFor();
    await dismissInstallHint(p, t);
    await p.evaluate(() => document.fonts.ready);
    await p.waitForTimeout(650);
    return { p, action, viewport, t };
}

export async function session(p, dir) {
    await mkdir(dir, { recursive: true });
    const shots = {};
    const capture = async (name, target = null, extra = {}) => {
        const box = target ? await target.boundingBox() : null;
        const file = name + '.png';
        await p.screenshot({ path: dir + '/' + file, scale: 'device' });
        const focus = box ? roundBox(box) : null;
        shots[name] = { file, focus, ...extra };
        console.log(dir, name, focus);
        await writeFile(dir + '/shots.json', JSON.stringify(shots, null, 2));
    };
    return capture;
}

export async function swipe(p, record = null, start = 576, distance = 360) {
    const n = record ? 16 : 12;
    const points = Array.from({ length: n + 1 }, (_, i) => [190, start - Math.round((distance * i) / n)]);
    await touchDrag(p, points, {
        pointOptions: { id: 1, radiusX: 4, radiusY: 4, force: 0.75 },
        endDelay: record ? 175 : 0,
        settleDelay: 350,
        onStep: async (i, pt) => {
            if (record) {
                await record(i, pt);
            } else {
                await p.waitForTimeout(17);
            }
        },
    });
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
