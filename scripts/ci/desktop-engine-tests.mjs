#!/usr/bin/env node

/**
 * Runs the tests of the native app that need the real evb-engine. `cargo test`
 * ignores them, because the engine must stand beside the test program.
 *
 *   node scripts/ci/desktop-engine-tests.mjs --tests <test program> --engine <evb-engine> [--tessdata <folder>]
 *
 * The scan fixtures need the `fixture-codec` example of evb-raster-io.
 *
 * Every ignored test of the program runs, except the ones named below. A new
 * one therefore runs without an entry here, and must not need private files.
 */

import { execFile } from 'node:child_process';
import { chmodSync, copyFileSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs, promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const REPO_ROOT = path.resolve(import.meta.dirname, '../..');
const TEST_TIMEOUT_MS = 400_000;
const WORKERS = 2;
const LETTER = Object.freeze({ width: 612, height: 792 });

/** Ignored tests that are not tests of the app against the engine. */
export const NOT_ENGINE_TESTS = Object.freeze({
    'application::instance::predecessor::': 'the child half of the live owner test',
    'roundtrip::adapter': 'the child half of scripts/release/roundtrip',
    'store::tests::foreign::measure_a_large_save': 'a measurement by hand',
    'ocr::models::tests::pinned_models_download_from_evb_ocr_models': 'downloads every model',
    'ocr::models::tests::ocr_p10_repair_real_pinned_model_and_recognize_generated_pdf': 'needs a chosen engine, model and file',
    'assistant::chat::tests::as5_spike_real_claude_cli': 'talks to a real assistant',
    'assistant::secrets::tests::system_credential_service_round_trip': 'writes to the credential service of the system',
    'search::tests::worker_answers_windows_from_the_real_engine': 'a probe that prints answers for a named file',
    'search::tests::probe_view_session_replies': 'a probe that prints answers for a named file',
});

/**
 * @param {string} listing Output of `<test program> --ignored --list`.
 * @returns {string[]}
 */
export function selectEngineTests(listing) {
    const tests = listing
        .split(/\r?\n/u)
        .filter((line) => line.endsWith(': test'))
        .map((line) => line.slice(0, -': test'.length));
    const unknown = Object.keys(NOT_ENGINE_TESTS).filter((name) => !tests.some((test) => test.startsWith(name)));
    if (unknown.length > 0) {
        throw new Error(`These excluded tests are gone, remove them from NOT_ENGINE_TESTS: ${unknown.join(', ')}`);
    }
    const selected = tests.filter((test) => !Object.keys(NOT_ENGINE_TESTS).some((name) => test.startsWith(name)));
    if (selected.length === 0) {
        throw new Error('The test program lists no engine test');
    }
    return selected;
}

/**
 * libtest succeeds when a name matches nothing, so the count is the proof.
 * @param {string} output
 */
export function ranOneTest(output) {
    return /^test result: ok\. 1 passed; 0 failed;/mu.test(output);
}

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

/** @param {string} folder @param {string | undefined} tessdata */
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
    if (tessdata) {
        mkdirSync(path.join(folder, 'tessdata'));
        // The app would download the two that help English, so a test never needs the network.
        for (const model of ['eng', 'fra', 'ita_old']) {
            copyFileSync(path.join(tessdata, `${model}.traineddata`), path.join(folder, `tessdata/${model}.traineddata`));
        }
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

/** @param {{tests: string, engine: string, tessdata?: string}} options */
async function main(options) {
    const root = mkdtempSync(path.join(tmpdir(), 'evb-engine-tests-'));
    try {
        const program = path.join(root, 'bin/desktop-tests');
        mkdirSync(path.dirname(program));
        copyFileSync(options.tests, program);
        copyFileSync(options.engine, path.join(root, 'bin/evb-engine'));
        chmodSync(program, 0o755);
        chmodSync(path.join(root, 'bin/evb-engine'), 0o755);
        const fixtures = path.join(root, 'fixtures');
        await writeOcrFixtures(path.join(fixtures, 'ocr'), options.tessdata);
        await writeScanFixtures(path.join(fixtures, 'scan'));

        const listing = await execFileAsync(program, ['--ignored', '--list'], { maxBuffer: 16 * 1024 * 1024 });
        const queue = selectEngineTests(listing.stdout);
        const total = queue.length;
        /** @type {string[]} */
        const failed = [];
        const worker = async (/** @type {number} */ number) => {
            for (let test = queue.shift(); test !== undefined; test = queue.shift()) {
                // Each test starts with its own files, so none depends on another.
                const work = path.join(root, `work-${String(number)}`);
                cpSync(fixtures, work, { recursive: true });
                mkdirSync(path.join(work, 'pages'));
                mkdirSync(path.join(work, 'edits'));
                mkdirSync(path.join(work, 'temporary'));
                const started = Date.now();
                const { output, error } = await execFileAsync(program, [test, '--exact', '--ignored', '--nocapture'], {
                    cwd: path.join(REPO_ROOT, 'desktop'),
                    timeout: TEST_TIMEOUT_MS,
                    killSignal: 'SIGKILL',
                    maxBuffer: 64 * 1024 * 1024,
                    env: {
                        ...process.env,
                        EVB_PAGES_CHECK_DIR: path.join(work, 'pages'),
                        PILOT_EDIT_DIR: path.join(work, 'edits'),
                        EVB_NEXT_STORE_DIR: path.join(work, 'store'),
                        EVB_OCR_CHECK_DIR: path.join(work, 'ocr'),
                        EVB_SCAN_CHECK_DIR: path.join(work, 'scan'),
                        TMPDIR: path.join(work, 'temporary'),
                    },
                }).then(
                    ({ stdout, stderr }) => ({ output: `${stdout}\n${stderr}`, error: null }),
                    (cause) => ({ output: `${String(cause.stdout)}\n${String(cause.stderr)}`, error: cause }),
                );
                const seconds = ((Date.now() - started) / 1000).toFixed(1);
                if (error === null && ranOneTest(output)) {
                    console.log(`ok ${seconds}s ${test}`);
                } else {
                    failed.push(test);
                    console.log(`FAILED ${seconds}s ${test}\n${output.slice(-6000)}`);
                }
                rmSync(work, { recursive: true, force: true });
            }
        };
        await Promise.all(Array.from({ length: WORKERS }, (_, number) => worker(number)));
        console.log(`${String(total - failed.length)} of ${String(total)} engine tests passed`);
        if (failed.length > 0) {
            console.log(`Failed:\n${failed.join('\n')}`);
            process.exitCode = 1;
        }
    } finally {
        rmSync(root, { recursive: true, force: true });
    }
}

if (process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const { values } = parseArgs({
        options: { tests: { type: 'string' }, engine: { type: 'string' }, tessdata: { type: 'string' } },
    });
    if (!values.tests || !values.engine) {
        throw new Error('usage: desktop-engine-tests.mjs --tests <test program> --engine <evb-engine> [--tessdata <folder>]');
    }
    await main({ tests: values.tests, engine: values.engine, tessdata: values.tessdata });
}
