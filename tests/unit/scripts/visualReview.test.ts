import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { decodePng as decode, encodePng as encode } from '@scripts/lib/raster-io-codec.mjs';
import { describe, expect, it, onTestFinished } from 'vitest';
import { LOCALE_CODES } from '@i18n-core';
import { sha256 } from '@scripts/visual-review/capture';
import { classifyCapture, compareCapture, readBaseline, type TReviewRow } from '@scripts/visual-review/compare';
import { planReview, PROFILES } from '@scripts/visual-review/plan';
import { writeReview } from '@scripts/visual-review/report';
import { groupSheets } from '@scripts/visual-review/sheets';
import { STATES } from '@scripts/visual-review/states';

const runtime = { server: 'prebuilt', chromium: '123', dpr: 1, host: 'test' };
const checkout = { revision: 'abc', dirty: false };

function screenshot(red: number) {
    const data = new Uint8Array(3 * 2 * 3);
    data[12] = red;
    return Buffer.from(encode({ data, width: 3, height: 2, channels: 3 }));
}

function rows(args: string[]): TReviewRow[] {
    return planReview(args).cases.map(({ id, state, profile, locale }) => ({
        id,
        profile,
        locale,
        state: state.id,
        review: state.review,
        fixtures: [],
        notes: [],
        comparison: null,
        rerun: `pnpm run visual:review --states=${state.id} --profiles=${profile.id} --locales=${locale}`,
        image: `images/${id}.png`,
        aria: `accessibility/${id}.txt`,
        sha256: sha256(screenshot(0)),
        error: null,
        diagnostic: null,
    }));
}

async function folder() {
    const dir = await mkdtemp(join(tmpdir(), 'visual-review-'));
    onTestFinished(() => rm(dir, { recursive: true, force: true }));
    for (const name of ['images', 'before', 'sheets']) {
        await mkdir(join(dir, name));
    }
    return dir;
}

describe('visual review', () => {
    it('keeps the default bounded and expands all shipped locales in catalog order with one stable ID per combination', () => {
        expect(planReview([]).cases.map((row) => row.id)).toEqual(STATES.map((s) => `${s.id}--wide--en`));
        const all = planReview(['--', '--profiles=all', '--locales=all']).cases;
        const ids = new Set(all.map((row) => row.id));
        expect(ids.size).toBe(STATES.length * PROFILES.length * LOCALE_CODES.length);
        expect(ids.size).toBe(all.length);
        expect(planReview(['--states=print,reader,reader', '--profiles=phone', '--locales=pt-BR']).cases.map((row) => row.id)).toEqual([
            'reader--phone--pt-BR',
            'print--phone--pt-BR',
        ]);
        expect(() => planReview(['--states=print,typo'])).toThrow('Unknown --states');
        expect(() => planReview(['--locales=fr-FR'])).toThrow('Unknown --locales');
        expect(() => planReview(['--profiles='])).toThrow('Unknown --profiles');
        expect(
            classifyCapture({
                image: 'images/settings.png',
                error: null,
                notes: ['Label clipped'],
                comparison: {
                    status: 'changed',
                    image: 'before/settings.png',
                    pixels: 1,
                    maxDelta: 1,
                    bounds: { left: 0, top: 0, right: 0, bottom: 0 },
                },
            }),
        ).toMatchObject({
            kind: 'changed',
            badge: 'CHANGED*',
            needsAttention: true,
            subtle: false,
            cliLabel: 'changed',
        });
    });

    it('keeps comparisons adjacent and paginates without losing a capture', () => {
        const selection = rows(['--states=crop,print', '--profiles=wide,phone', '--locales=all']);
        const sheets = groupSheets(selection);
        expect(sheets.flatMap((s) => s.tiles)).toEqual(selection);
        for (const sheet of sheets) {
            expect(new Set(sheet.tiles.map((row) => row.state)).size).toBe(1);
            expect(new Set(sheet.tiles.map((row) => row.profile.id)).size).toBe(1);
            expect(sheet.tiles.length).toBeLessThanOrEqual(9);
        }
        expect(groupSheets(rows([])).flatMap((s) => s.tiles.map((row) => row.state))).toEqual(STATES.map((s) => s.id));
    });

    it('checks baseline bytes, matches by ID and carries over a changed original with exact pixel bounds', async () => {
        const dir = await folder(),
            out = await folder();
        const [row] = rows(['--states=reader']);
        if (!row?.image) {
            throw new Error('Missing capture');
        }
        const path = 'example.pdf';
        row.fixtures.push({ path, sha256: sha256(Buffer.from('first')) });
        await writeFile(join(dir, row.image), screenshot(0));
        await writeFile(join(dir, 'manifest.json'), JSON.stringify({ schemaVersion: 1, runtime, checkout, captures: [row] }));
        const baseline = await readBaseline(dir);
        expect(await compareCapture(baseline, runtime, out, row)).toEqual({ status: 'identical' });
        const revised = { ...row, fixtures: [{ path, sha256: sha256(Buffer.from('second')) }] };
        expect(await compareCapture(baseline, runtime, out, revised)).toMatchObject({ status: 'incompatible' });
        expect(await compareCapture(baseline, { ...runtime, chromium: '124' }, out, row)).toMatchObject({ status: 'incompatible' });
        expect(await compareCapture(baseline, runtime, out, { ...row, id: 'other' })).toMatchObject({ status: 'missing' });
        await writeFile(join(out, row.image), screenshot(21));
        const result = await compareCapture(baseline, runtime, out, { ...row, sha256: sha256(screenshot(21)) });
        expect(result).toMatchObject({ status: 'changed', pixels: 1, maxDelta: 21, bounds: { left: 1, top: 1, right: 1, bottom: 1 } });
        expect(await readFile(join(out, `before/${row.id}.png`))).toEqual(screenshot(0));
        await writeFile(join(dir, row.image), screenshot(1));
        expect(await compareCapture(baseline, runtime, out, row)).toMatchObject({ status: 'unavailable' });
    });

    it('separates one-level pixel differences without losing the comparison or demoting a layout warning', async () => {
        const out = await folder();
        const captures = rows(['--states=start,settings,reader']);
        for (const row of captures) {
            if (!row.image) {
                throw new Error('Missing capture');
            }
            const image = `before/${row.id}.png`;
            const maxDelta = row.state === 'reader' ? 100 : 1;
            await writeFile(join(out, image), screenshot(maxDelta));
            await writeFile(join(out, row.image), screenshot(0));
            row.comparison = { status: 'changed', image, pixels: 1, maxDelta, bounds: { left: 1, top: 1, right: 1, bottom: 1 } };
            if (row.state === 'settings') {
                row.notes.push('Label clipped');
            }
        }
        const result = await writeReview(out, { runtime, checkout, baseline: { runtime, checkout }, captures });
        expect(result.summary).toContain('3 changed');
        const html = await readFile(join(out, 'index.html'), 'utf8');
        const priority = html.slice(html.indexOf('Inspect first'), html.indexOf('</nav>'));
        expect(priority).toContain('settings--wide--en');
        expect(priority).toContain('reader--wide--en');
        expect(priority).not.toContain('start--wide--en');
        expect(html).toContain('Only 1/255 channel differences (1)');
        expect(html).toContain('href="before/start--wide--en.png"');
    });

    it('keeps failed cells distinct in a portable, escaped report and emits a real PNG sheet', async () => {
        const out = await folder();
        const [ok, other] = rows(['--states=start,settings']);
        if (!ok?.image || !other?.image) {
            throw new Error('Missing state');
        }
        await writeFile(join(out, ok.image), screenshot(0));
        const failed = {
            ...other,
            error: '<script>oops</script>',
            diagnostic: 'failures/state.png',
            image: null,
            aria: null,
            sha256: null,
        };
        const result = await writeReview(out, { runtime, checkout, baseline: null, captures: [ok, failed] });
        expect(result.failed).toBe(1);
        const html = await readFile(join(out, 'index.html'), 'utf8');
        expect(html).toContain('href="failures/state.png"');
        expect(html).toContain('&lt;script&gt;');
        expect(html).not.toContain(out);
        expect(html).not.toContain(other.image);
        expect(decode(await readFile(join(out, 'sheets/overview-1.png'))).width).toBeGreaterThan(1000);
        const baseline = await readBaseline(out);
        expect(baseline.byId.get(other.id)?.sha256).toBeNull();
    });
});
