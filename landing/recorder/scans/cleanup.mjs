import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { writeFile } from 'node:fs/promises';
import { basename } from 'node:path';
import { button, fixture, hash, label, openScan, session, verifyEnds } from './session.mjs';

async function take(browser, mode, locale) {
    const t = (en, ru) => (locale === 'ru' ? ru : en);
    const dir = '.devkit/scans-v2/clean-scans/' + mode + '-' + locale;
    const inputHash = await hash(fixture);
    const { p, action, viewport } = await openScan(browser, mode, locale);
    const snap = await session(p, dir);
    const tool = t('Scan cleanup', 'Очистка скана');
    let copy;
    try {
        if (mode === 'wide') {
            const direct = button(p, tool);
            await direct.hover();
            await p.waitForTimeout(2400);
            await snap('scissors', direct);
            execFileSync('magick', [
                dir + '/scissors.png',
                '-crop',
                '628x206+2080+0',
                '+repage',
                '-strip',
                '-quality',
                '90',
                'landing/public/films/clean-scans/v2-wide' + (locale === 'ru' ? '-ru' : '') + '.webp',
            ]);
            await direct.click();
            await button(p, t('Clean up', 'Очистить')).waitFor();
            await snap('wide-preview');
            return;
        }
        const more = button(p, t('More tools', 'Ещё'));
        await snap('reader', more);
        await action(more);
        await p.waitForTimeout(480);
        const command = mode === 'phone' ? p.getByRole('menuitem', { name: tool, exact: true }) : label(p, tool);
        await snap('menu');
        const row = await command.boundingBox();
        assert(row.y > 50 && row.y + row.height < viewport.height - 20, 'cleanup not in menu viewport');
        await snap('tool', command);
        await action(command);
        const count = label(p, t('4 source pages → 4 output pages', '4 исходных страниц → 4 страниц результата'));
        await count.waitFor({ state: mode === 'phone' ? 'attached' : 'visible', timeout: 60000 });
        await p.waitForTimeout(2100);
        const original = label(p, t('Original', 'Оригинал'));
        const cleaned = label(p, t('Cleaned', 'Результат'));
        await snap('preview', original);
        await action(original);
        await p.waitForTimeout(750);
        await snap('original', cleaned);
        await action(cleaned);
        await p.waitForTimeout(800);
        if (mode === 'phone') {
            const controls = button(p, t('Controls', 'Управление'));
            await snap('edges', controls);
            await action(controls);
            await count.waitFor();
            await p.waitForTimeout(460);
            await snap('count', count);
            const back = button(p, t('Back', 'Назад'));
            await snap('back', back);
            await action(back);
            await controls.waitFor();
            await p.waitForTimeout(550);
        } else {
            await snap('edges', count);
        }
        const clean = button(p, t('Clean up', 'Очистить'));
        await snap('run', clean);
        await action(clean);
        await p.waitForTimeout(180);
        await snap('processing');
        const save = button(p, t('Save as…', 'Сохранить как…'));
        await save.waitFor({ timeout: 90000 });
        await p.waitForTimeout(620);
        await snap('done', save);
        const dl = p.waitForEvent('download');
        await action(save);
        const download = await dl;
        const name = basename(download.suggestedFilename());
        assert.notEqual(name, basename(fixture));
        assert(name.endsWith('.pdf'));
        copy = dir + '/' + name;
        await download.saveAs(copy);
        assert.match(execFileSync('pdfinfo', [copy], { encoding: 'utf8' }), /Pages:\s+4\b/);
        await p.waitForTimeout(1200);
        await snap('saved');
    } catch (err) {
        await snap('error');
        throw err;
    } finally {
        await p.close();
    }
    for (const [src, key] of [
        [copy, 'result'],
        [fixture, 'input'],
    ]) {
        await verifyEnds(browser, mode, locale, src, dir, key);
    }
    const resultHash = await hash(copy);
    assert.notEqual(inputHash, resultHash);
    assert.equal(inputHash, await hash(fixture));
    await writeFile(
        dir + '/proof.json',
        JSON.stringify({ inputHash, resultHash, copy, fixture, viewport, locale, mode, pages: 4 }, null, 2),
    );
}

const browser = await chromium.launch({ channel: process.env.CHROME_CHANNEL || 'chrome', executablePath: process.env.CHROME_EXECUTABLE });
try {
    for (const id of process.argv.slice(2)) {
        const [mode, locale] = id.split('-');
        await take(browser, mode, locale);
    }
} finally {
    await browser.close();
}
