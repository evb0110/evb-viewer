import { execFileSync } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import { PDFDocument, StandardFonts, rgb } from 'pdf-lib';
import { chromium } from 'playwright';

const dir = '.devkit/extract-pages';
await mkdir(dir, { recursive: true });
const pdf = await PDFDocument.create();
const face = await pdf.embedFont(StandardFonts.HelveticaBold);
const ink = (hex) => rgb(...hex.match(/../g).map((v) => parseInt(v, 16) / 255));
const colors = ['2D6579', 'C64F32', '0C766A', '855780', '2549A0', '556E3C'];
for (let i = 0; i < colors.length; i++) {
    const p = pdf.addPage([600, 330]);
    const color = ink(colors[i]);
    p.drawRectangle({ x: 0, y: 0, width: 600, height: 330, color: ink('fff9e9') });
    p.drawText('ATLAS', { x: 95, y: 282, font: face, size: 18, color });
    p.drawText(String(i + 1), { x: 24, y: 76, size: 210, font: face, color });
    p.drawCircle({ x: 390 + i * 22, y: 208 + (i % 2) * 26, size: 60, color: ink('ffc567') });
    for (let k = 0; k < 3; k++) {
        let path = 'M 0 0 ';
        for (let x = 0; x <= 600; x += 5) {
            const y = 25 + 100 * (x / 600) + Math.sin(x / 58 + i * 4 + k) * Math.min(55, x / 6) + (1 - k) * 43 * (x / 600);
            path += 'L ' + x + ' ' + -y + ' ';
        }
        p.drawSvgPath(path + 'L 600 0 Z', { x: 0, y: 0, color, opacity: 0.4 + k * 0.25 });
    }
}
const fixture = dir + '/Atlas.pdf';
await writeFile(fixture, await pdf.save());
const locale = process.argv[2] || 'en';
if (!['en', 'ru', 'de', 'nl', 'pt', 'pt-BR', 'fr', 'it', 'es'].includes(locale)) {
    throw new Error('Unknown locale');
}
const touch = process.argv[3] === 'touch';
const prefix = dir + '/' + locale + (touch ? '-touch' : '');
const browser = await chromium.launch();
try {
    const page = await browser.newPage({
        locale: locale === 'pt' ? 'pt-PT' : locale,
        viewport: touch ? { width: 390, height: 844 } : { width: 1180, height: 1200 },
        deviceScaleFactor: 2,
        isMobile: touch,
        hasTouch: touch,
        colorScheme: 'light',
    });
    const targets = {};
    const act = async (key, btn) => {
        const { x, y, width, height } = await btn.boundingBox();
        targets[key] = [x + width * 0.5, y + height * 0.5];
        if (touch) {
            await btn.tap();
        } else {
            await btn.click();
        }
    };
    const shot = async (name, delay = 220) => {
        await page.waitForTimeout(delay);
        await page.screenshot({ path: prefix + '-' + name + '.png', clip: touch ? undefined : { x: 0, y: 0, width: 640, height: 1200 } });
    };
    await page.addInitScript(() => {
        Reflect.set(window, 'showSaveFilePicker', undefined);
        Reflect.set(window, 'showOpenFilePicker', undefined);
    });
    await page.goto(process.env.VIEWER_ORIGIN || 'https://web.evb-viewer.com/', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    const chooser = page.waitForEvent('filechooser');
    await page
        .getByRole('button', {
            name: /^(Open File|Открыть файл|Datei öffnen|Abrir (archivo|ficheiro|arquivo)|Bestand openen|Ouvrir un fichier|Apri file)$/i,
        })
        .first()
        .click();
    await (await chooser).setFiles(fixture);
    const sidebar = page
        .getByRole('button', {
            name: /^(Toggle Sidebar|Боковая панель|Seitenleiste umschalten|Panneau latéral|Panel lateral|Mostra\/nascondi barra laterale|Alternar Painel Lateral|Zijbalk in-\/uitschakelen)$/i,
        })
        .first();
    await sidebar.waitFor();
    if (!touch) {
        const dismiss = page.getByRole('button', {
            name: /^Dismiss install|^Скрыть подсказку|^Hinweis zur Installation|^Masquer l.invite|^Ocultar (sugerencia|sugestão)|^Nascondi il suggerimento|^Hint voor installatie/i,
        });
        if (await dismiss.isVisible()) {
            await dismiss.click();
        }
    }
    await page.getByText('ATLAS', { exact: true }).first().waitFor({ state: 'attached' });
    await shot('open', 500);
    await act('sidebar', sidebar);
    await page.locator('[data-thumbnail-page="2"] img, [data-thumbnail-page="2"] canvas').first().waitFor();
    await shot('sidebar', 600);
    for (const n of [2, 3, 5]) {
        const btn = page.locator('[data-thumbnail-page="' + n + '"] .pdf-thumbnail-selection-toggle');
        await btn.scrollIntoViewIfNeeded();
        if (!touch) {
            await btn.hover();
            await shot('hover' + n, 150);
        }
        await act('page' + n, btn);
        await page.mouse.move(700, 300);
        await shot('s' + n, 350);
    }
    const extract = page.locator('.page-selection-bar-actions').getByRole('button', {
        name: /^(Extract to New PDF|Извлечь в новый PDF|Extraheren naar nieuwe PDF|Extraer a nuevo PDF|Extraire vers un nouveau PDF|Estrai in nuovo PDF|In neue PDF extrahieren|Extrair para Novo PDF)$/,
    });
    console.log(
        locale,
        await sidebar.getAttribute('aria-label'),
        await extract.getAttribute('aria-label'),
        await page.locator('.page-selection-bar-label').innerText(),
    );
    if (!touch) {
        await extract.hover();
    }
    await shot('ready', 700);
    const file = page.waitForEvent('download');
    await act('extract', extract);
    const download = await file;
    const result = prefix + '-out.pdf';
    await download.saveAs(result);
    const pageNumbers = (path) => execFileSync('pdftotext', [path, '-'], { encoding: 'utf8' }).replace(/[^0-9]/g, '');
    if (pageNumbers(result) !== '235' || pageNumbers(fixture) !== '123456') {
        throw new Error('Unexpected page order in extracted or original PDF');
    }
    await page.getByText(download.suggestedFilename(), { exact: true }).first().waitFor({ state: 'attached' });
    await page.mouse.move(700, 300);
    await shot('result', 850);
    await writeFile(prefix + '.json', JSON.stringify(targets));
    console.log(targets);
} finally {
    await browser.close();
}
