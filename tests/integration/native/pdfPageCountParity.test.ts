import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtemp, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, relative, resolve } from 'node:path';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

const TIMEOUT_MS = 180_000;
const FIXTURES_ROOT = resolve('tests/fixtures');

async function listPdfFixtures(dir: string): Promise<string[]> {
    const entries = await readdir(dir, { withFileTypes: true });
    const nested = await Promise.all(
        entries.map((entry) => {
            const path = join(dir, entry.name);
            if (entry.isDirectory()) {
                return listPdfFixtures(path);
            }
            return Promise.resolve(entry.name.toLowerCase().endsWith('.pdf') ? [path] : []);
        }),
    );
    return nested.flat().sort();
}

/** A one-level page tree whose root `/Count` may disagree with its kids. */
function pageTreePdf(declaredCount: number, kidCount: number) {
    const objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        `<< /Type /Pages /Count ${String(declaredCount)} /Kids [${Array.from({ length: kidCount }, (_, index) => `${String(index + 3)} 0 R`).join(' ')}] >>`,
        ...Array.from({ length: kidCount }, () => '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>'),
    ];
    let body = '%PDF-1.4\n';
    const offsets: number[] = [];
    for (const [index, object] of objects.entries()) {
        offsets.push(body.length);
        body += `${String(index + 1)} 0 obj\n${object}\nendobj\n`;
    }
    const xrefOffset = body.length;
    body += `xref\n0 ${String(objects.length + 1)}\n0000000000 65535 f \n`;
    body += offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`).join('');
    body += `trailer\n<< /Size ${String(objects.length + 1)} /Root 1 0 R >>\nstartxref\n${String(xrefOffset)}\n%%EOF\n`;
    return Buffer.from(body, 'latin1');
}

function readExternalOraclePageCount(pdfPath: string) {
    const pdfinfo = resolveExternalPdfOracle('pdfinfo');
    const stdout = execFileSync(pdfinfo, [pdfPath], { encoding: 'utf8' });
    const match = /^Pages:\s+(\d+)\b/mu.exec(stdout);
    if (!match) {
        throw new Error(`pdfinfo did not report a page count for ${pdfPath}`);
    }
    const pdfinfoCount = Number.parseInt(match[1]!, 10);

    const qpdfProbe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (qpdfProbe.error === undefined && qpdfProbe.status === 0) {
        const qpdf = spawnSync('qpdf', ['--show-npages', pdfPath], { encoding: 'utf8' });
        if (qpdf.status === 0 || qpdf.status === 3) {
            expect(Number.parseInt(qpdf.stdout.trim(), 10)).toBe(pdfinfoCount);
        }
    }
    return pdfinfoCount;
}

describe('getPdfPageCount parity with independent external PDF oracles', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, { force: true, recursive: true });
            tempRoot = '';
        }
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it(
        'matches the external page count across all fixtures, including encrypted PDFs and damaged page trees',
        async () => {
            tempRoot = await mkdtemp(join(tmpdir(), 'pdf-page-count-parity-'));
            const inputs = await listPdfFixtures(FIXTURES_ROOT);
            expect(inputs.length).toBeGreaterThan(60);
            expect(inputs).toContain(join(FIXTURES_ROOT, 'pdf-raster/encrypted.pdf'));

            const mismatches: string[] = [];
            for (const input of inputs) {
                const rel = relative(FIXTURES_ROOT, input).replace(/\\/gu, '/');
                const current = await getPdfPageCount(input);
                const oracle = readExternalOraclePageCount(input);
                if (current !== oracle) {
                    mismatches.push(`${rel}: ${String(current)} != ${String(oracle)}`);
                }
            }
            expect(mismatches).toEqual([]);
            expect(await getPdfPageCount(join(FIXTURES_ROOT, 'pdf-raster/encrypted.pdf'))).toBe(1);

            const validTreePath = join(tempRoot, 'count-matches-3-kids.pdf');
            const overstatesPath = join(tempRoot, 'count-overstates-5-for-3-kids.pdf');
            const understatesPath = join(tempRoot, 'count-understates-2-for-3-kids.pdf');
            await Promise.all([
                writeFile(validTreePath, pageTreePdf(3, 3)),
                writeFile(overstatesPath, pageTreePdf(5, 3)),
                writeFile(understatesPath, pageTreePdf(2, 3)),
            ]);
            expect(await getPdfPageCount(validTreePath)).toBe(3);
            // As in the original desktop reader, page count reports the declared value.
            // The separate mutation admission step must still reject these trees.
            expect(await getPdfPageCount(overstatesPath)).toBe(5);
            expect(await getPdfPageCount(understatesPath)).toBe(2);
            for (const input of [overstatesPath, understatesPath]) {
                await expect(runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [input])).rejects.toThrow(/page tree is damaged/iu);
            }
        },
        TIMEOUT_MS,
    );
});
