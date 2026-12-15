import { mkdir, writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';

export const center = ([x, y, w, h]) => [Math.round(x + w / 2), Math.round(y + h / 2)];
export async function bounds(locator) {
    const rect = await locator.boundingBox();
    if (!rect) {
        throw new Error('Missing control: ' + locator);
    }
    return [rect.x, rect.y, rect.width, rect.height].map(Math.round);
}

export async function record(slug, view, lang, task) {
    const phone = view === 'phone';
    const viewport = phone ? { width: 390, height: 844 } : { width: 1056, height: 762 };
    const story = { slug, view, lang, ...viewport, steps: [] };
    const dir = '.devkit/tutorials/' + slug + '/' + view + '/' + lang;
    await mkdir(dir, { recursive: true });
    const browser = await chromium.launch({
        channel: process.env.CHROME_CHANNEL || 'chrome',
        executablePath: process.env.CHROME_EXECUTABLE,
    });
    try {
        const page = await browser.newPage({
            locale: lang,
            viewport,
            deviceScaleFactor: 4,
            isMobile: phone,
            hasTouch: phone,
            colorScheme: 'light',
        });
        page.setDefaultTimeout(10000);
        await page.addInitScript(() => {
            Reflect.set(window, 'showOpenFilePicker', undefined);
            Reflect.set(window, 'showSaveFilePicker', undefined);
        });
        await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
        await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
        const button = (name) => page.getByRole('button', { name, exact: true }).first();
        const sidebar = phone
            ? page.getByRole('menuitemcheckbox', { name: lang === 'ru' ? 'Страницы и закладки' : 'Pages and bookmarks', exact: true })
            : button(lang === 'ru' ? 'Боковая панель' : 'Toggle Sidebar');
        const more = button(lang === 'ru' ? 'Ещё' : 'More tools');
        const act = async (locator) => (phone ? locator.tap() : locator.click());
        const open = async (path) => {
            const chooser = page.waitForEvent('filechooser');
            await act(button(lang === 'ru' ? 'Открыть файл' : 'Open File'));
            await (await chooser).setFiles(path);
            await (phone ? more : sidebar).waitFor();
            await page.locator('.page_container[data-page="1"] canvas:visible').first().waitFor();
            const dismiss = page.getByRole('button', { name: /^Dismiss install|^Скрыть подсказку/i });
            if (await dismiss.isVisible()) {
                await dismiss.click();
            }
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
        function detail([x, y, w, h], cw = 268, ch = 116) {
            return [
                Math.max(0, Math.min(viewport.width - cw, Math.round(x + (w - cw) / 2))),
                Math.max(0, Math.min(viewport.height - ch, Math.round(y + (h - ch) / 2))),
                cw,
                ch,
            ];
        }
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
            const session = await page.context().newCDPSession(page);
            const move = (type, top) => session.send('Input.dispatchTouchEvent', { type, touchPoints: top ? [{ x, y: top }] : [] });
            await move('touchStart', y);
            for (let i = 1; i <= ticks; i++) {
                const top = Math.round(y - (i * delta) / ticks);
                await move('touchMove', top);
                await shot(0.1, { from: [x, Math.round(y - ((i - 1) * delta) / ticks)], pointer: [x, top], drag: true, click: false }, 35);
            }
            await page.waitForTimeout(140);
            await move('touchEnd');
            await session.detach();
            await page.waitForTimeout(400);
        };
        await task({ page, dir, phone, button, more, sidebar, open, act, step, shot, detail, target, wheel, swipe });
        await writeFile(dir + '/story.json', JSON.stringify(story, null, 2) + '\n');
        console.log(
            dir,
            story.steps.map(({ id, shots }) => [id, shots.reduce((sum, s) => sum + s.seconds, 0)]),
        );
    } finally {
        await browser.close();
    }
}
