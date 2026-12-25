#!/usr/bin/env node
/**
 * Writes the files that the desktop tests against the real engine read.
 *
 *   node scripts/ci/write-engine-test-fixtures.mjs --out <folder> --tessdata <folder>
 *
 * `ocr` gets typed and scanned pages and the models, `scan` the scan cleanup
 * pages. Needs pdftoppm, and the `fixture-codec` example of evb-raster-io.
 */
import { execFile } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { parseArgs, promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const REPO_ROOT = path.resolve(import.meta.dirname, '../..');
const LETTER = Object.freeze({ width: 612, height: 792 });

/**
 * @typedef {{width: number, height: number, lines?: string[], jpeg?: {bytes: Buffer, width: number, height: number}}} IPage
 */

/**
 * A page reads its `lines` in Helvetica, or shows its picture over the whole page.
 * @param {IPage[]} pages
 */
export function writePdf(pages) {
    /** @type {Buffer[]} */
    const objects = [];
    /** @param {string} head @param {Uint8Array} body */
    const stream = (head, body) =>
        Buffer.concat([Buffer.from(`<< ${head} /Length ${String(body.length)} >>\nstream\n`), body, Buffer.from('\nendstream')]);
    const pageId = (/** @type {number} */ index) => 4 + 3 * index;
    objects.push(Buffer.from('<< /Type /Catalog /Pages 2 0 R >>'));
    objects.push(
        Buffer.from(
            `<< /Type /Pages /Kids [${pages.map((_, i) => `${String(pageId(i))} 0 R`).join(' ')}] /Count ${String(pages.length)} >>`,
        ),
    );
    objects.push(Buffer.from('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'));
    for (const [index, { width, height, lines = [], jpeg }] of pages.entries()) {
        const id = pageId(index);
        const content = jpeg
            ? `q ${String(width)} 0 0 ${String(height)} 0 0 cm /Im1 Do Q`
            : lines.map((line, row) => `BT /F1 28 Tf 72 ${String(height - 100 - 60 * row)} Td (${line}) Tj ET`).join('\n');
        const resources = jpeg ? `/XObject << /Im1 ${String(id + 2)} 0 R >>` : '/Font << /F1 3 0 R >>';
        objects.push(
            Buffer.from(
                `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${String(width)} ${String(height)}] ` +
                    `/Resources << ${resources} >> /Contents ${String(id + 1)} 0 R >>`,
            ),
            stream('', Buffer.from(content)),
            jpeg
                ? stream(
                      `/Type /XObject /Subtype /Image /Width ${String(jpeg.width)} /Height ${String(jpeg.height)} ` +
                          '/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode',
                      jpeg.bytes,
                  )
                : Buffer.from('null'),
        );
    }
    const parts = [Buffer.from('%PDF-1.7\n')];
    let size = parts[0]?.length ?? 0;
    const offsets = objects.map((body, index) => {
        const at = size;
        const part = Buffer.concat([Buffer.from(`${String(index + 1)} 0 obj\n`), body, Buffer.from('\nendobj\n')]);
        parts.push(part);
        size += part.length;
        return at;
    });
    const count = String(objects.length + 1);
    parts.push(
        Buffer.from(
            `xref\n0 ${count}\n0000000000 65535 f \n${offsets.map((at) => `${String(at).padStart(10, '0')} 00000 n \n`).join('')}` +
                `trailer\n<< /Size ${count} /Root 1 0 R >>\nstartxref\n${String(size)}\n%%EOF\n`,
        ),
    );
    return Buffer.concat(parts);
}

/**
 * A page with a picture of `lines` and no text, as a scanner leaves it.
 * @param {string} folder @param {string[]} lines @returns {Promise<IPage>}
 */
async function scannedPage(folder, lines) {
    const typed = path.join(folder, 'typed.pdf');
    writeFileSync(typed, writePdf([{ ...LETTER, lines }]));
    // 612 by 792 points at 200 dots per inch.
    await execFileAsync('pdftoppm', ['-r', '200', '-jpeg', '-singlefile', typed, path.join(folder, 'typed')]);
    const bytes = readFileSync(path.join(folder, 'typed.jpg'));
    return { ...LETTER, jpeg: { bytes, width: 1700, height: 2200 } };
}

/** @param {string} folder @param {string} tessdata */
async function writeOcrFixtures(folder, tessdata) {
    mkdirSync(folder, { recursive: true });
    const scanned = await scannedPage(folder, ['Hello World', 'English Test 123']);
    const second = await scannedPage(folder, ['Page number 2']);
    const files = {
        'scanned.pdf': [scanned],
        'chapter.pdf': [await scannedPage(folder, ['Chapter', 'Alpha', 'Bravo'])],
        'mixed.pdf': [{ ...LETTER, lines: ['Born digital preface text'] }, second],
        'blank.pdf': [LETTER],
        'r15.pdf': [{ width: 540, height: 700 }],
    };
    for (const [name, pages] of Object.entries(files)) {
        writeFileSync(path.join(folder, name), writePdf(pages));
    }
    mkdirSync(path.join(folder, 'tessdata'));
    // The app would download the two that help English, so a test never needs the network.
    for (const model of ['eng', 'fra', 'ita_old']) {
        copyFileSync(path.join(tessdata, `${model}.traineddata`), path.join(folder, `tessdata/${model}.traineddata`));
    }
}

/** @param {string} folder */
async function writeScanFixtures(folder) {
    mkdirSync(folder, { recursive: true });
    const scans = path.join(REPO_ROOT, 'tests/fixtures/electron/scans');
    copyFileSync(path.join(scans, 'reckendorf-1895-scan-1-page.pdf'), path.join(folder, 'one-page.pdf'));
    copyFileSync(path.join(scans, 'reckendorf-1895-scan-2-pages.pdf'), path.join(folder, 'two-pages.pdf'));
    await execFileAsync(process.execPath, [path.join(REPO_ROOT, 'desktop/scripts/make-scan-witnesses.mjs'), folder]);
}

const { values } = parseArgs({ options: { out: { type: 'string' }, tessdata: { type: 'string' } } });
if (!values.out || !values.tessdata) {
    throw new Error('Usage: write-engine-test-fixtures.mjs --out <folder> --tessdata <folder>');
}
await writeOcrFixtures(path.resolve(values.out, 'ocr'), path.resolve(values.tessdata));
await writeScanFixtures(path.resolve(values.out, 'scan'));
