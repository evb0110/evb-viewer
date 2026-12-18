import { execFileSync } from 'node:child_process';
import { basename, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
    assertCorpus,
    BENCHMARK_SCENARIOS,
    BENCHMARK_WASM_ARTIFACTS,
    createReceipt,
    summarizeSamples,
} from '../../../scripts/benchmark-wasm-engines.mjs';
import { REQUIRED_WEB_WASM_ASSETS } from '../../../scripts/wasm-artifacts.mjs';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');

describe('benchmark-wasm-engines', () => {
    it('tracks exactly the six canonical WASM artifacts without legacy C++ engines or glue', () => {
        const expected = REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => basename(relativePath));
        expect(BENCHMARK_WASM_ARTIFACTS).toEqual(expected);
        expect(BENCHMARK_WASM_ARTIFACTS).toHaveLength(6);
        for (const file of BENCHMARK_WASM_ARTIFACTS) {
            expect(file.endsWith('.wasm')).toBe(true);
            expect(file).not.toMatch(/tesseract|qpdf|djvulibre|scan-cleanup|pdf-page-ops|raster-io|image-combine/u);
        }
        expect(BENCHMARK_SCENARIOS).toEqual(['compile', 'engine', 'viewer']);
    });

    it('verifies matching corpus pins and rejects digest mismatches', () => {
        const corpus = {
            schemaVersion: 1,
            artifacts: [{ file: 'evb-engine.wasm', bytes: 128, sha256: 'a'.repeat(64) }],
            fixtures: [{ file: 'tests/fixtures/optimize-typeset-photo.pdf', bytes: 64, sha256: 'b'.repeat(64) }],
            models: [],
            fonts: [],
        };
        expect(() => assertCorpus(corpus, structuredClone(corpus))).not.toThrow();
        const drifted = structuredClone(corpus);
        drifted.artifacts[0]!.sha256 = 'c'.repeat(64);
        expect(() => assertCorpus(corpus, drifted)).toThrow('Corpus pin mismatch for evb-engine.wasm');
    });

    it('emits deterministic summary percentiles and receipts', () => {
        const first = summarizeSamples([10, 20, 30, 40, 50]);
        const second = summarizeSamples([50, 10, 40, 20, 30]);
        expect(first).toEqual(second);
        expect(first.p50).toBe(30);
        expect(first.p95).toBe(50);

        const receipt = createReceipt(
            {
                gitSha: '0'.repeat(40),
                runtime: {
                    os: 'darwin',
                    osRelease: '0',
                    arch: 'arm64',
                    cpu: 'test',
                    logicalCpus: 4,
                    hostMemoryBytes: 1024,
                    node: process.versions.node,
                    electron: null,
                    chrome: null,
                    v8: process.versions.v8,
                },
                corpus: { schemaVersion: 1, artifacts: [], fixtures: [], models: [], fonts: [] },
            },
            { scenario: 'engine', artifact: 'evb-engine.wasm', mode: 'cold-process', variant: 'optimize-pdf' },
            [{ metrics: { wallMs: 42 } }, { metrics: { wallMs: 48 } }],
        );
        expect(receipt.sampleCount).toBe(2);
        expect(receipt.metrics.wallMs?.p50).toBe(42);
    });

    it('prints six-artifact CLI usage for --help', () => {
        const help = execFileSync(process.execPath, [resolve(REPO_ROOT, 'scripts/benchmark-wasm-engines.mjs'), '--help'], {
            encoding: 'utf8',
        });
        expect(help).toContain('six-artifact WASM directory');
        expect(help).toContain('compile, engine, viewer');
    });
});
