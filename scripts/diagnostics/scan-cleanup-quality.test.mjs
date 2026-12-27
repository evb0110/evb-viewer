import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const { ink, scoreSheet, summarize, checkLetters } = await import(new URL('./scan-cleanup-corpus-verify.mjs', import.meta.url).href);

const before = ink({ width: 7, pixels: Uint8Array.from({ length: 42 }, (_, i) => ([2, 5].includes(i % 7) ? 0 : 255)) });
const row = { before, after: before };
const spread = { layout: 'two-page-spread' };

test('losing just one of two folio digits fails the whole book even with ink left', () => {
    const sheet = { id: 'synthetic-page-number-only', leaves: [{ groups: [{}], kind: 'text' }] };
    const after = ink({ width: 7, pixels: Uint8Array.from({ length: 42 }, (_, i) => (i % 7 === 2 ? 0 : 255)) });
    const good = { ...row, semanticMode: 'bw', inspected: true };
    const leaves = [...scoreSheet(sheet, [good]), ...scoreSheet(sheet, [{ ...good, after }])];
    const result = summarize([{ leaves }]);
    assert.equal(result.books.fail, 1);
    assert.equal(result.causes.erased, 1);
    assert.deepEqual(result.pages, { total: 2, pass: 1, fail: 1, unknown: 0 });
});

test('a dropped or duplicate half keeps both intended leaves in the denominator', () => {
    const left = { ...row, half: 'left' };
    for (const rows of [[], [left], [left, left]]) {
        const result = summarize([{ leaves: scoreSheet(spread, rows) }]);
        assert.equal(result.causes.split, 2);
        assert.equal(result.pages.fail, 2);
    }
    const right = { ...row, half: 'right' };
    assert.equal(summarize([{ leaves: scoreSheet(spread, [right, left]) }]).causes.readingOrder, 2);
    assert.equal(summarize([{ leaves: scoreSheet(spread, [left, right]) }]).books.unknown, 1);
});

test('several reasons require one intervention and errors cannot pass', () => {
    const leaves = scoreSheet({ tone: true, tilt: 4 }, [
        {
            before,
            after: { dark: 0, edge: 0 },
            semanticMode: 'bw',
            angle: 0,
            sizeOutlier: true,
        },
    ]);
    const result = summarize([{ leaves }, { leaves: [], error: true }]);
    assert.equal(result.pages.fail, 1);
    assert.equal(result.books.unknown, 1);
    assert.deepEqual(
        Object.keys(result.causes).filter((key) => result.causes[key]),
        ['tilt', 'erased', 'blank', 'mode', 'size'],
    );
});

test('a failed private book reports counts without its path or engine diagnostics', async (t) => {
    const dir = await mkdtemp(join(tmpdir(), 'scan-private-'));
    t.after(() => rm(dir, { recursive: true, force: true }));
    await writeFile(join(dir, 'distinctive-title.pdf'), 'invalid');
    const result = spawnSync(process.execPath, ['scripts/diagnostics/scan-cleanup-corpus-verify.mjs', '--quality', dir], {
        encoding: 'utf8',
        env: { ...process.env, EVB_ENGINE_PATH: join(dir, 'missing') },
    });
    assert.equal(result.status, 1);
    assert.equal(result.stderr, '');
    assert.doesNotMatch(result.stdout, /distinctive-title|scan-private|missing|details/);
    assert.equal(JSON.parse(result.stdout).books.unknown, 1);
});

const { inspect } = await import('./scan-cleanup-books.mjs');
/** @param {{paper?:number,offset?:number,angle?:number,mode?:string,remove?:boolean,extra?:number,tone?:number,gray?:number,scale?:number,size?:number}} [options] */
function sample({
    paper = 255,
    offset = 0,
    angle = 0,
    mode = 'bw',
    remove = false,
    extra = 0,
    tone,
    gray = 0,
    scale = 1,
    size = 100,
} = {}) {
    const points = [30, 30, 31, 30, 30, 31, 31, 31];
    const leaf = { groups: [{ points, tone }, { points: [70, 70] }], kind: tone == null ? 'text' : 'plate', offset: 0 };
    const sheet = { rtl: false, dimensions: [100, 100], leaves: [leaf], layout: 'single-uncut-page', tilt: 0 };
    const pixels = new Uint8Array(10000).fill(paper);
    if (!remove) {
        for (let i = 0; i < points.length; i += 2) {
            pixels[(points[i + 1] ?? 0) * 100 + (points[i] ?? 0) + offset] = gray;
        }
    }
    pixels[7070 + offset] = 0;
    pixels.fill(0, 5010, 5010 + extra);
    const rendered = { width: 100, pixels };
    const output = {
        half: 'full',
        before,
        after: ink(rendered),
        semanticMode: mode,
        angle,
        renderGeometry: {
            inputWidthPx: 100,
            inputHeightPx: 100,
            outputWidthPx: 100,
            outputHeightPx: 100,
            canvasWidthPx: 100,
            canvasHeightPx: 100,
            placementOffsetXPx: offset,
            placementOffsetYPx: 0,
            forwardTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, scale, 0],
                ],
            },
        },
    };
    inspect(sheet, leaf, output, rendered, [size, 100]);
    checkLetters([{ letter: 1 }, { letter: 1 }, output]);
    return { sheet, output };
}

for (const [cause, change] of Object.entries({
    erased: { remove: true },
    leftover: { extra: 12 },
    crop: { offset: -32 },
    margins: { offset: -25 },
    tilt: { angle: 0.51 },
    letter: { scale: 1.04 },
    mode: { mode: 'grayscale', gray: 95 },
})) {
    test('generated page detects ' + cause, () => {
        /** @param {Parameters<typeof sample>[0]} options */
        const score = (options) => {
            const { sheet, output } = sample(options);
            return scoreSheet(sheet, [output])[0];
        };
        assert.equal(score({}).status, 'pass');
        assert.ok(score(change).faults.includes(cause));
    });
}
test('tone patches must survive even when the mode is correct', () => {
    /** @param {number} gray */
    const score = (gray) => {
        const { sheet, output } = sample({ tone: 120, gray, mode: 'grayscale' });
        return scoreSheet(sheet, [output])[0];
    };
    assert.equal(score(120).status, 'pass');
    assert.deepEqual(score(30).faults, ['mode']);
});

test('a clean sheet must keep its physical size and a blank must stay empty', () => {
    const { sheet, output } = sample();
    const leaf = sheet.leaves[0];
    assert.ok(leaf);
    leaf.kind = 'clean';
    const pixels = new Uint8Array(10000).fill(255);
    for (const i of [3030, 3031, 3130, 3131, 7070]) {
        pixels[i] = 0;
    }
    /** @param {number} size */
    const score = (size) => {
        inspect(sheet, leaf, output, { pixels, width: 100 }, [size, 48]);
        return scoreSheet(sheet, [output])[0];
    };
    assert.equal(score(48).status, 'pass');
    assert.deepEqual(score(60).faults, ['size']);
    leaf.groups = [];
    pixels.fill(255);
    output.after = ink({ pixels, width: 100 });
    assert.equal(score(48).status, 'pass');
    pixels.fill(0, 4000, 4015);
    output.after = ink({ pixels, width: 100 });
    assert.ok(score(48).faults.includes('blank'));
});
test('right to left leaves must appear in reading order', () => {
    const { sheet, output } = sample();
    sheet.layout = spread.layout;
    sheet.rtl = true;
    assert.ok(sheet.leaves[0]);
    sheet.leaves.push(sheet.leaves[0]);
    const rows = ['right', 'left'].map((half) => ({ ...output, half }));
    assert.equal(summarize([{ leaves: scoreSheet(sheet, rows) }]).pages.pass, 2);
    assert.equal(summarize([{ leaves: scoreSheet(sheet, rows.reverse()) }]).causes.readingOrder, 2);
    assert.equal(summarize([{ leaves: scoreSheet(sheet, rows.slice(1)) }]).causes.split, 2);
});

test('grey text passes on white paper only', () => {
    for (const paper of [245, 244]) {
        const { sheet, output } = sample({ paper, mode: 'grayscale' });
        const result = summarize([{ leaves: scoreSheet(sheet, [output]) }]);
        assert.equal(result.greyTextPages, 1);
        assert.equal(result.causes.mode, Number(paper < 245));
    }
});
test('the right leaf of grammar 06 is blank despite the binding shadow', () => {
    const leaves = scoreSheet({ ...spread, id: 'spread-grammar-06' }, [
        { ...row, half: 'left' },
        { before, half: 'right', after: { dark: 0, edge: 0 } },
    ]);
    assert.equal(leaves[1].status, 'pass');
});
