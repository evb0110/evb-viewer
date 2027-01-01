import { mkdir, writeFile } from 'node:fs/promises';
import {
    bounds,
    center,
    chooseFiles,
    createAppTranslator,
    dismissInstallHint,
    frameDetail,
    launchChrome,
    openViewerPage,
    touchDrag,
} from '../guides/browser.mjs';

export { bounds, center };

export async function record(slug, view, lang, task) {
    const phone = view === 'phone';
    const viewport = phone ? { width: 390, height: 844 } : { width: 1056, height: 762 };
    const story = { slug, view, lang, ...viewport, steps: [] };
    const dir = '.devkit/tutorials/' + slug + '/' + view + '/' + lang;
    await mkdir(dir, { recursive: true });
    const t = await createAppTranslator(lang);
    const browser = await launchChrome();
    try {
        const page = await openViewerPage(browser, { viewport, locale: lang, phone, timeout: 10000 });
        const button = (name) => page.getByRole('button', { name, exact: true }).first();
        const sidebar = phone
            ? page.getByRole('menuitemcheckbox', { name: t('mobile.pagesAndBookmarks'), exact: true })
            : button(t('toolbar.toggleSidebar'));
        const more = button(t('toolbar.moreTools'));
        const act = async (locator) => (phone ? locator.tap() : locator.click());
        const open = async (path) => {
            await chooseFiles(page, button(t('toolbar.openPdf')), path, phone);
            await (phone ? more : sidebar).waitFor();
            await page.locator('.page_container[data-page="1"] canvas:visible').first().waitFor();
            await dismissInstallHint(page, t);
            await page.waitForTimeout(650);
        };
        let index = 0;
        const step = (id) => story.steps.push({ id, shots: [] });
        const shot = async (seconds, params = {}, ms = 300) => {
            if (ms) {
                await page.waitForTimeout(ms);
            }
            const file = String(++index).padStart(3, '0') + '.png';
            await page.screenshot({ path: dir + '/' + file });
            story.steps.at(-1).shots.push({ file, seconds, ...params });
        };
        const detail = (box, cw = 268, ch = 116) => frameDetail(box, viewport, cw, ch);
        const target = async (locator, seconds, box, params = {}) => {
            const focus = await bounds(locator);
            if (!phone) {
                await locator.hover();
            }
            await shot(seconds, { focus, detail: box || detail(focus), ...params }, phone ? 180 : 650);
        };
        const wheel = async (x, y, delta, ticks = 10) => {
            await page.mouse.move(x, y);
            for (let i = 0; i < ticks; i++) {
                await page.mouse.wheel(0, delta / ticks);
                await shot(0.1, { pointer: [x, y], from: [x, y], click: false }, 40);
            }
        };
        const swipe = async (x, y, delta, ticks = 10) => {
            const points = Array.from({ length: ticks + 1 }, (_, i) => [x, Math.round(y - (i * delta) / ticks)]);
            await touchDrag(page, points, {
                endDelay: 140,
                settleDelay: 400,
                onStep: async (i, pt) => {
                    if (i > 0) {
                        await shot(0.1, { from: points[i - 1], pointer: pt, drag: true, click: false }, 35);
                    }
                },
            });
        };
        await task({ page, dir, phone, t, button, more, sidebar, open, act, step, shot, detail, target, wheel, swipe });
        await writeFile(dir + '/story.json', JSON.stringify(story, null, 2) + '\n');
        console.log(
            dir,
            story.steps.map(({ id, shots }) => [id, shots.reduce((sum, s) => sum + s.seconds, 0)]),
        );
    } finally {
        await browser.close();
    }
}
