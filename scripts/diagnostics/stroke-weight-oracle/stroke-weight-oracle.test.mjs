import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const scriptDirectory = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = resolve(scriptDirectory, '../../..');
const calibrationPath = resolve(scriptDirectory, 'calibration.json');
const pythonPath = resolve(scriptDirectory, 'stroke_weight_oracle.py');
const rustPath = resolve(repositoryRoot, 'native/scan-cleanup/src/bw.rs');

const calibration = JSON.parse(await readFile(calibrationPath, 'utf8'));

test('Rust stroke-budget constants match the tracked oracle calibration', async () => {
    const rust = await readFile(rustPath, 'utf8');
    const mappings = new Map([
        ['calibrationDpi', 'STROKE_BUDGET_CALIBRATION_DPI'],
        ['componentAreaMinPx', 'STROKE_BUDGET_COMPONENT_AREA_MIN_PX'],
        ['componentHeightMinPxAt300Dpi', 'STROKE_BUDGET_COMPONENT_HEIGHT_MIN_PX_AT_300_DPI'],
        ['componentHeightMaxPxAt300Dpi', 'STROKE_BUDGET_COMPONENT_HEIGHT_MAX_PX_AT_300_DPI'],
        ['componentWidthMinPxAt300Dpi', 'STROKE_BUDGET_COMPONENT_WIDTH_MIN_PX_AT_300_DPI'],
        ['componentWidthMaxPxAt300Dpi', 'STROKE_BUDGET_COMPONENT_WIDTH_MAX_PX_AT_300_DPI'],
        ['lineClusterGapHeightFraction', 'STROKE_BUDGET_LINE_CLUSTER_GAP_HEIGHT_FRACTION'],
        ['minimumLineComponents', 'STROKE_BUDGET_MINIMUM_LINE_COMPONENTS'],
        ['localWindowMm', 'STROKE_BUDGET_LOCAL_WINDOW_MM'],
        ['localWindowMinComponents', 'STROKE_BUDGET_MINIMUM_LOCAL_COMPONENTS'],
        ['offenderRatio', 'STROKE_BUDGET_TOLERANCE_RATIO'],
    ]);
    for (const [jsonName, rustName] of mappings) {
        const match = rust.match(new RegExp(`const ${rustName}: [^=]+ = ([0-9.]+);`));
        assert.ok(match, `missing Rust constant ${rustName}`);
        assert.equal(Number(match[1]), calibration[jsonName], `${rustName} drifted`);
    }
    assert.equal(calibration.connectivity, 8);
    assert.equal(calibration.roundingRule, 'half-away-from-zero');
    assert.deepEqual(
        Object.keys(calibration).sort(),
        [...mappings.keys(), 'connectivity', 'roundingRule'].sort(),
        'every calibration key must be pinned against Rust or asserted explicitly',
    );
});

test('Python and Rust use the same half-away rounding at 312.5 DPI', async () => {
    const python = process.env.EVB_PYTHON ?? 'python3';
    const { stdout } = await execFileAsync(python, [pythonPath, '--calibration', calibrationPath, '--print-eligibility', '--dpi', '312.5']);
    assert.deepEqual(JSON.parse(stdout), {
        minimumArea: 9,
        minimumHeight: 13,
        maximumHeight: 73,
        minimumWidth: 2,
        maximumWidth: 208,
    });
});

test('a page without ink does not pass the gate', async () => {
    const python = process.env.EVB_PYTHON ?? 'python3';
    const root = await mkdtemp(resolve(tmpdir(), 'evb-stroke-white-'));
    const image = resolve(root, 'white.pgm');
    const report = resolve(root, 'report.json');
    try {
        await writeFile(image, Buffer.concat([Buffer.from('P5\n600 400\n255\n'), Buffer.alloc(600 * 400, 255)]));
        await assert.rejects(execFileAsync(python, [pythonPath, '--image', image, '--dpi', '300', '--out', report]), { code: 1 });
        const { pages, summary } = JSON.parse(await readFile(report, 'utf8'));
        assert.equal(pages[0].status, 'measured');
        assert.equal(summary.offenderCount, 0);
        assert.equal(summary.gatePass, false);
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});

test('calibration cannot pass when the measured ink vanishes', async () => {
    const reference = resolve(scriptDirectory, 'calibration/s5-line-stroke-budget-green.json');
    const report = JSON.parse(await readFile(reference, 'utf8'));
    for (const page of report.pages) {
        Object.assign(page, {
            eligibleComponentCount: 0,
            subFloorComponentCount: 0,
            measuredLineCount: 0,
            sparseLineCount: 0,
            pageMedianWidthMm: null,
            pageFallbackMeasuredLineCount: 0,
            pageFallbackTrusted: false,
            offenderCount: 0,
            maxLineP95P50Ratio: 0,
            lines: [],
        });
    }
    Object.assign(report.summary, {
        subFloorComponentCount: 0,
        offenderCount: 0,
        offendingPageCount: 0,
        corpusMaxP95P50Ratio: 0,
        gatePass: true,
    });
    const root = await mkdtemp(resolve(tmpdir(), 'evb-stroke-calibration-'));
    const current = resolve(root, 'no-ink.json');
    /** @param {string} path */
    const guard = (path) =>
        execFileAsync(process.execPath, [resolve(scriptDirectory, 'assert-calibration.mjs'), '--report', path, '--reference', reference]);
    try {
        await writeFile(current, JSON.stringify(report));
        await guard(reference);
        await assert.rejects(guard(current), /lost its calibration ink evidence/u);
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});
