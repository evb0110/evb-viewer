import {describe, expect, it} from 'vitest';
import {assertCorpus, createReceipt, summarizeSamples} from '@scripts/benchmark-wasm-engines.mjs';

const artifact = {file: 'evb-pdf-page-ops.wasm', bytes: 9_622_856, sha256: 'a'.repeat(64)};
const fixture = {file: 'page-0.pdf', bytes: 1024, sha256: 'b'.repeat(64)};
const corpus = {schemaVersion: 1, artifacts: [artifact], fixtures: [fixture], models: [], fonts: []};
const context = {
    gitSha: 'c'.repeat(40),
    runtime: {
        os: 'darwin',
        osRelease: '25.0.0',
        arch: 'arm64',
        cpu: 'Apple M1',
        logicalCpus: 8,
        hostMemoryBytes: 16 * 1024 ** 3,
        node: '26.13.1',
        electron: null,
        chrome: null,
        v8: '15.1',
    },
    corpus,
} satisfies Parameters<typeof createReceipt>[0];
const group = {scenario: 'compile', mode: 'cold-process', variant: 'per-worker', artifact: artifact.file};

describe('WASM benchmark receipts', () => {
    it('keeps repeatable percentiles and intervals for the same sample distribution', () => {
        const values = Array.from({length: 40}, (_, index) => index + 1);
        const result = summarizeSamples(values);
        expect(result).toEqual(summarizeSamples(values.toReversed()));
        expect(result).toMatchObject({p50: 20, p95: 38});
        expect(result.ci95.p50).toEqual([14, 26]);
        expect(result.ci95.p95).toEqual([34, 40]);
        expect(() => summarizeSamples([Infinity])).toThrow('finite measurement');
    });

    it('serializes provenance and raw measurements and counts missing latency observations', () => {
        const samples = [
            {metrics: {rssBytes: 4096, linearHeapBytes: 65_536}, details: {sameError: false}},
            {metrics: {rssBytes: 8192, linearHeapBytes: 65_536, signalToHostCatchMs: 2}, details: {sameError: true}},
        ];
        const receipt = createReceipt(context, group, samples);
        const jsonl = JSON.stringify(receipt) + '\n';
        expect(jsonl).toBe(JSON.stringify(createReceipt(context, group, samples)) + '\n');
        expect(JSON.parse(jsonl)).toEqual({
            schemaVersion: 1,
            ...context,
            ...group,
            cache: {profile: null, network: null, persisted: null},
            sampleCount: 2,
            uncertainty: expect.stringContaining('95% percentile bootstrap'),
            metrics: {
                linearHeapBytes: {sampleCount: 2, ...summarizeSamples([65_536, 65_536])},
                rssBytes: {sampleCount: 2, ...summarizeSamples([4096, 8192])},
                signalToHostCatchMs: {sampleCount: 1, ...summarizeSamples([2])},
            },
            samples,
        });
        expect(() => createReceipt(context, group, [])).toThrow('empty receipt');
    });

    it('rejects drift in either a staged artifact or a generated workload', () => {
        expect(() => assertCorpus(corpus, structuredClone(corpus))).not.toThrow();
        expect(() => assertCorpus(corpus, {...corpus, artifacts: [{...artifact, bytes: artifact.bytes + 1}]})).toThrow(
            'Corpus pin mismatch for evb-pdf-page-ops.wasm',
        );
        expect(() => assertCorpus(corpus, {...corpus, fixtures: [{...fixture, sha256: 'd'.repeat(64)}]})).toThrow(
            'Corpus pin mismatch for page-0.pdf',
        );
        expect(() => assertCorpus(corpus, {...corpus, schemaVersion: 2})).toThrow('Corpus schema');
    });
});
