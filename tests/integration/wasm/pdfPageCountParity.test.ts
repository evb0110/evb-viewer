import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, relative, resolve } from 'node:path';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { parsePdfPageSizeSidecarHeader } from '@evb/scan-cleanup/core/pdfPageSizes';
import { runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { getPdfPageCount, QPDF_OUTPUT_SUCCESS_EXIT_CODES, QPDF_TIMEOUT_MS } from '@electron/pdf/pdfPageCount';
import { parseQpdfPageCount } from '@pdf-core/qpdfCommands';
import { loadStagedWasmFixture } from '../stagedWasmFixture';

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

/** The page count `getPdfPageCount` returned before it used the document query: the page-size sidecar header, else qpdf. */
async function readPageCountThroughSidecar(pdfPath: string, scratchDir: string) {
    const sidecarPath = join(scratchDir, 'page-sizes.jsonl');
    try {
        await runDesktopPageOpsWasm(
            loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm').path,
            { kind: 'pageSizes', inputPath: pdfPath, outputPath: sidecarPath, metadataOnly: true },
            { timeoutMs: QPDF_TIMEOUT_MS },
        );
        const [header = ''] = (await readFile(sidecarPath, 'utf8')).split('\n', 1);
        return parsePdfPageSizeSidecarHeader(JSON.parse(header) as unknown).pageCount;
    } catch {
        const result = await runDesktopQpdfWasm(
            { command: 'page-count', inputPath: pdfPath },
            { timeoutMs: QPDF_TIMEOUT_MS, allowedExitCodes: QPDF_OUTPUT_SUCCESS_EXIT_CODES },
        );
        return parseQpdfPageCount(result.stdout);
    } finally {
        await rm(sidecarPath, { force: true });
    }
}

// Inputs: staged PageOps and pinned qpdf WASM, every checked-in PDF fixture, and generated page trees with a wrong `/Count`.
describe('getPdfPageCount parity with the page-size sidecar path', () => {
    let tempRoot = '';
    let uninstallPageOpsQpdfLane: (() => void) | null = null;

    beforeAll(() => {
        uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    });

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, { force: true, recursive: true });
            tempRoot = '';
        }
    });

    afterAll(async () => {
        await Promise.all([shutdownQpdfWasmWorkers(), shutdownPdfPageOpsWorkers()]);
        uninstallPageOpsQpdfLane?.();
        uninstallPageOpsQpdfLane = null;
    });

    it(
        'returns the previous page count for every fixture, encrypted and damaged page trees included',
        async () => {
            tempRoot = await mkdtemp(join(tmpdir(), 'pdf-page-count-parity-'));
            const crafted = [
                ['count-matches-3-kids.pdf', pageTreePdf(3, 3)],
                ['count-overstates-5-for-3-kids.pdf', pageTreePdf(5, 3)],
                ['count-understates-2-for-3-kids.pdf', pageTreePdf(2, 3)],
            ] as const;
            const inputs = await listPdfFixtures(FIXTURES_ROOT);
            for (const [name, bytes] of crafted) {
                const path = join(tempRoot, name);
                await writeFile(path, bytes);
                inputs.push(path);
            }
            expect(inputs).toContain(join(FIXTURES_ROOT, 'pdf-raster/encrypted.pdf'));

            const mismatches: string[] = [];
            for (const input of inputs) {
                const [current, previous] = [await getPdfPageCount(input), await readPageCountThroughSidecar(input, tempRoot)];
                if (current !== previous) {
                    mismatches.push(`${relative(FIXTURES_ROOT, input)}: ${String(current)} != ${String(previous)}`);
                }
            }

            expect(inputs.length).toBeGreaterThan(60);
            expect(mismatches).toEqual([]);
            expect(await getPdfPageCount(join(tempRoot, 'count-overstates-5-for-3-kids.pdf'))).toBe(5);
            expect(await getPdfPageCount(join(FIXTURES_ROOT, 'pdf-raster/encrypted.pdf'))).toBe(1);
        },
        TIMEOUT_MS,
    );
});
