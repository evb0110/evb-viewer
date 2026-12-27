import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const { ink, scoreSheet, summarize } = await import(new URL('./scan-cleanup-corpus-verify.mjs', import.meta.url).href);

const before = ink({ width: 7, pixels: Uint8Array.from({ length: 42 }, (_, i) => ([2, 5].includes(i % 7) ? 0 : 255)) });
const row = { before, after: before };
const spread = { layout: 'two-page-spread' };

test('losing just one of two folio digits fails the whole book even with ink left', () => {
    const sheet = { id: 'synthetic-page-number-only' };
    const after = ink({ width: 7, pixels: Uint8Array.from({ length: 42 }, (_, i) => (i % 7 === 2 ? 0 : 255)) });
    const leaves = [...scoreSheet(sheet, [row]), ...scoreSheet(sheet, [{ before, after }])];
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
    assert.deepEqual(result.causes, { split: 0, crop: 0, tilt: 1, erased: 1, blank: 1, mode: 1, size: 1, readingOrder: 0 });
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
