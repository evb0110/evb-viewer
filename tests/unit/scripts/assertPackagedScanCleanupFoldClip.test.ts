import { spawnSync } from 'node:child_process';
import { chmod, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IFoldClipSmokeModule {
    assertExpectedFoldClip: (metadata: unknown, field: string, label: string) => void;
    parseArgs: (argv: string[]) => { enginePath: string };
    runPackagedEngineFoldClipSmoke: (enginePath: string) => {
        leftGeometry: Record<string, unknown>;
        rightGeometry: Record<string, unknown>;
    };
    writeSyntheticSpreadCohortPdf: (pdfPath: string) => void;
}

const SCRIPT_PATH = resolve(process.cwd(), 'scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs');

async function loadModule(): Promise<IFoldClipSmokeModule> {
    return import(pathToFileURL(SCRIPT_PATH).href);
}

describe('assert-packaged-scan-cleanup-fold-clip', () => {
    it('parses positional and --engine arguments', async () => {
        const { parseArgs } = await loadModule();
        expect(parseArgs(['/path/to/evb-engine'])).toEqual({ enginePath: '/path/to/evb-engine' });
        expect(parseArgs(['--engine', '/path/to/evb-engine'])).toEqual({ enginePath: '/path/to/evb-engine' });
        expect(() => parseArgs([])).toThrow(/Usage:/u);
        expect(() => parseArgs(['--worker', 'a', '--wasm', 'b'])).toThrow(/Usage:/u);
    });

    it('synthesizes a 7-page spread+cohort PDF using Node builtins', async () => {
        const { writeSyntheticSpreadCohortPdf } = await loadModule();
        const dir = await mkdtemp(join(tmpdir(), 'evb-fold-clip-pdf-'));
        try {
            const pdfPath = join(dir, 'spread-cohort.pdf');
            writeSyntheticSpreadCohortPdf(pdfPath);
            const raw = await readFile(pdfPath, 'latin1');
            expect(raw.startsWith('%PDF-1.4\n')).toBe(true);
            expect(raw).toContain('/Count 7');
            expect(raw).toContain('/MediaBox [0 0 288 86.4]');
            expect(raw).toContain('/MediaBox [0 0 230.4 288]');
            expect(raw.trimEnd().endsWith('%%EOF')).toBe(true);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('runs scan-detect and scan-convert against the engine CLI and validates 37px fold clips', async () => {
        if (process.platform === 'win32') {
            return;
        }
        const dir = await mkdtemp(join(tmpdir(), 'evb-fold-clip-stub-'));
        try {
            const stubPath = join(dir, 'evb-engine-stub');
            const stubSource = `#!/usr/bin/env node
const fs = require('node:fs');
const path = require('node:path');
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => { input += chunk; });
process.stdin.on('end', () => {
    const req = JSON.parse(input.trim());
    fs.mkdirSync(req.scratch, { recursive: true });
    if (req.job.kind === 'scan-detect') {
        fs.writeFileSync(path.join(req.scratch, 'records.bin'), 'records');
        process.stdout.write(JSON.stringify({ type: 'result', result: { output: 'records.bin', kind: 'scan-detect', report: { pageCount: 7, outputMappings: [], perPageStreamSizes: [] } } }) + '\\n');
        return;
    }
    if (req.job.kind === 'scan-convert') {
        const clip = Number(process.env.TEST_FOLD_CLIP ?? '37');
        fs.writeFileSync(path.join(req.scratch, 'out.pdf'), '%PDF-1.4\\n%%EOF\\n');
        process.stdout.write(JSON.stringify({
            type: 'result',
            result: {
                output: 'out.pdf',
                kind: 'scan-convert',
                report: {
                    pageCount: 7,
                    outputMappings: [],
                    perPageStreamSizes: [
                        { sourcePageNumber: 1, half: 'left', renderGeometry: { canvasWidthPx: 320, canvasHeightPx: 400, foldClipRightPx: clip } },
                        { sourcePageNumber: 1, half: 'right', renderGeometry: { canvasWidthPx: 320, canvasHeightPx: 400, foldClipLeftPx: clip } },
                    ],
                },
            },
        }) + '\\n');
    }
});
`;
            await writeFile(stubPath, stubSource, 'utf8');
            await chmod(stubPath, 0o755);

            const okRun = spawnSync(process.execPath, [SCRIPT_PATH, stubPath], {
                encoding: 'utf8',
                env: { ...process.env, TEST_FOLD_CLIP: '37' },
            });
            expect(okRun.status, okRun.stderr).toBe(0);

            const staleRun = spawnSync(process.execPath, [SCRIPT_PATH, stubPath], {
                encoding: 'utf8',
                env: { ...process.env, TEST_FOLD_CLIP: '0' },
            });
            expect(staleRun.status).toBe(1);
            expect(staleRun.stderr).toContain('expected 37, got 0');
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });
});
