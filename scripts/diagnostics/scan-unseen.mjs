// Run from the checkout. The private JSONL manifest and both engines live outside it.
import { existsSync } from 'node:fs';
import { readFile, writeFile, mkdir, mkdtemp, rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import * as v from 'valibot';
import { PDFDocument } from 'pdf-lib';
import { resolveFixturePages } from './scan-cleanup-fixture-pages.mjs';

const [directory, stable, main, first = '0', last = '60', only] = process.argv.slice(2);
if (!directory || !stable || !main) {
    throw Error('Expected corpus directory, Stable binary and main binary');
}
if (only && !['stable', 'main'].includes(only)) {
    throw Error('Expected stable or main');
}
const foldX = v.pipe(v.number(), v.minValue(0.1), v.maxValue(0.9));
const entry = v.object({
    slot: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    group: v.picklist(['open', 'sealed']),
    sha256: v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/)),
    pages: v.pipe(v.number(), v.safeInteger(), v.minValue(16)),
    fold: v.optional(v.object({ page: v.pipe(v.number(), v.safeInteger()), x: foldX, offset: v.picklist([0.01, 0.03, 0.05]) })),
    folds: v.optional(v.record(v.string(), foldX)),
});
const root = resolve(directory);
/** @type {[string, string][]} */
const engines = [
    ['stable', resolve(stable)],
    ['main', resolve(main)],
];
for (const line of (await readFile(join(root, 'manifest'), 'utf8')).trim().split('\n')) {
    const { slot, group, sha256, pages, fold, folds } = v.parse(entry, JSON.parse(line));
    if (slot < Number(first) || slot >= Number(last)) {
        continue;
    }
    const dest = join(root, group, String(slot));
    await mkdir(dest, { recursive: true });
    const source = await readFile(join(root, slot + '.pdf'));
    if (createHash('sha256').update(source).digest('hex') !== sha256) {
        throw Error('Input checksum mismatch');
    }
    const input = await PDFDocument.load(source, { updateMetadata: false });
    if (input.getPageCount() !== pages) {
        throw Error('Page count disagreement');
    }
    const interior = new Set(Array.from({ length: 24 }, (_, i) => 13 + Math.round((i * (pages - 17)) / 23)));
    const selected = resolveFixturePages({ pageRange: { from: 1, to: pages } }).filter(
        (n) => pages <= 40 || n <= 12 || n > pages - 4 || interior.has(n),
    );
    const pdf = await PDFDocument.create();
    for (const page of await pdf.copyPages(
        input,
        selected.map((n) => n - 1),
    )) {
        pdf.addPage(page);
    }
    const sample = join(dest, 'sample.pdf');
    await writeFile(sample, await pdf.save());
    await writeFile(join(dest, 'pages.json'), JSON.stringify(selected));
    if (fold) {
        if (!selected[fold.page - 1] || folds?.[fold.page] !== fold.x) {
            throw Error('Missing or inconsistent source fold annotation');
        }
        await writeFile(join(dest, 'folds.json'), JSON.stringify(folds));
    }
    const choice = fold
        ? {
              [fold.page]: {
                  rotationDegrees: 0,
                  layoutOverride: 'spread',
                  excluded: false,
                  manualSplit: { rotationDegrees: 0, xNormalized: fold.x + fold.offset },
              },
          }
        : { 2: { rotationDegrees: 90, layoutOverride: 'auto', excluded: false, manualSplit: null } };
    await writeFile(join(dest, 'choice.json'), JSON.stringify(choice));
    for (const [name, binary] of slot % 2 ? [...engines].reverse() : engines) {
        if (only && only !== name) {
            continue;
        }
        if (!existsSync(binary)) {
            throw Error('Missing engine binary');
        }
        for (const mode of ['default', 'remembered']) {
            const output = join(dest, name + '-' + mode + '.pdf');
            if (existsSync(output) || existsSync(output + '.error') || existsSync(output + '.ms')) {
                throw Error('Use an empty output directory for a new measurement');
            }
            const scratch = await mkdtemp(join(dest, 'work-'));
            try {
                const start = performance.now();
                execFileSync(
                    process.execPath,
                    [
                        '--import',
                        'tsx',
                        'scripts/scan.ts',
                        '--source',
                        sample,
                        '--out',
                        output,
                        '--detection-cache',
                        scratch,
                        ...(mode === 'default' ? [] : ['--page-overrides', JSON.stringify(choice)]),
                    ],
                    { env: { ...process.env, EVB_ENGINE_PATH: binary, TMPDIR: scratch }, timeout: 1200000 },
                );
                await writeFile(output + '.ms', String(performance.now() - start));
            } catch (error) {
                await writeFile(output + '.error', String(error));
                process.exitCode = 1;
            } finally {
                await rm(scratch, { recursive: true, force: true });
            }
        }
    }
}
