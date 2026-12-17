import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import {
    BROWSER_SPEC_DURATION_SECONDS,
    DJVU_BROWSER_SPECS,
    ESBUILD_ONLY_BROWSER_SPECS,
    expandBrowserIntegrationShardMatrix,
    isEsbuildOnlyBrowserSpec,
    LANDING_BROWSER_ENTRY_TEST,
    listBrowserSpecs,
    listEsbuildOnlyBrowserSpecs,
    listNuxtAppBrowserSpecs,
    planBrowserIntegrationShards,
    selectBrowserShardSpecs,
    TESSDATA_BROWSER_SPECS,
} from '@scripts/lib/browser-integration-shards.mjs';
import {
    isNuxtAppReadyResponse,
    parseBrowserRunnerArgs,
    resolvePrebuiltNitroEntryPath,
    resolveRequestedMaxWorkers,
    shouldLaunchSharedChromiumServer,
} from '@scripts/run-browser-integration.mjs';
import { describe, expect, it } from 'vitest';

const shardNumbers = ['1', '2', '3', '4'];
const runner = resolve('scripts/run-browser-integration.mjs');

describe('browser integration shards', () => {
    it('covers every non-landing spec exactly once and spreads the four slowest specs', () => {
        const specs = listBrowserSpecs();
        const shards = shardNumbers.map((number) => selectBrowserShardSpecs(JSON.stringify(specs), number));
        const slowest =
            /\/(?:browserScanCleanupUi|documentReadingViewUi|browserDjvuConversionUi|browserRecentFileAvailabilityUi)\.test\.ts$/u;
        expect(shards.flat().sort()).toEqual(specs);
        expect(shards.flat()).not.toContain(LANDING_BROWSER_ENTRY_TEST);
        expect(shards.map((files) => files.filter((file) => slowest.test(file)).length)).toEqual([1, 1, 1, 1]);
    });

    it('intersects the full assignment with the PR selection and exits cleanly for an empty shard', () => {
        const specs = listBrowserSpecs();
        const full = JSON.stringify(specs);
        const requested = selectBrowserShardSpecs(full, '1').slice(0, 2);
        const scoped = JSON.stringify(requested);
        expect(requested).toHaveLength(2);
        expect(shardNumbers.map((number) => selectBrowserShardSpecs(scoped, number))).toEqual([requested, [], [], []]);
        expect(expandBrowserIntegrationShardMatrix([])).toEqual([]);
        expect(expandBrowserIntegrationShardMatrix(requested)).toEqual([1]);
        expect(expandBrowserIntegrationShardMatrix(specs)).toEqual([1, 2, 3, 4]);

        const result = spawnSync(process.execPath, [runner], {
            encoding: 'utf8',
            env: { ...process.env, EVB_BROWSER_INTEGRATION_SPECS: scoped, EVB_BROWSER_INTEGRATION_SHARD: '2' },
        });
        expect(result.status, result.stderr).toBe(0);
        expect(result.stdout.trim()).toBe('No selected browser integration specs for shard 2.');
    });

    it('rejects Landing and stale paths in the shard input', () => {
        expect(() => selectBrowserShardSpecs(JSON.stringify([LANDING_BROWSER_ENTRY_TEST]), '1')).toThrow('non-landing');
        expect(() => selectBrowserShardSpecs('["tests/integration/browser/missing.test.ts"]', '1')).toThrow('existing');
        expect(() => selectBrowserShardSpecs('[]', '5')).toThrow('shard number from 1 to 4');
    });

    it('accepts only Nuxt HTML responses when probing browser harness readiness', () => {
        const playwrightPlainResponse = new Response('Running', {
            status: 200,
            headers: { 'content-type': 'text/plain' },
        });
        expect(isNuxtAppReadyResponse(playwrightPlainResponse, 'Running')).toBe(false);

        const loadingHtmlResponse = new Response('<!DOCTYPE html><html><body>Loading...</body></html>', {
            status: 200,
            headers: { 'content-type': 'text/html; charset=utf-8' },
        });
        expect(isNuxtAppReadyResponse(loadingHtmlResponse, '<!DOCTYPE html><html><body>Loading...</body></html>')).toBe(false);

        const errorNuxtResponse = new Response('<div id="__nuxt"></div>', {
            status: 503,
            headers: { 'content-type': 'text/html; charset=utf-8' },
        });
        expect(isNuxtAppReadyResponse(errorNuxtResponse, '<div id="__nuxt"></div>')).toBe(false);

        const nuxtAppResponse = new Response('<!DOCTYPE html><html><body><div id="__nuxt"></div></body></html>', {
            status: 200,
            headers: { 'content-type': 'text/html; charset=utf-8' },
        });
        expect(isNuxtAppReadyResponse(nuxtAppResponse, '<!DOCTYPE html><html><body><div id="__nuxt"></div></body></html>')).toBe(true);
    });

    it('partitions the 13 esbuild-only specs from the 28 Nuxt UI specs with accurate shard flags', () => {
        const allSpecs = listBrowserSpecs();
        const esbuildSpecs = listEsbuildOnlyBrowserSpecs();
        const nuxtSpecs = listNuxtAppBrowserSpecs();

        expect(esbuildSpecs).toEqual([...ESBUILD_ONLY_BROWSER_SPECS]);
        expect(esbuildSpecs).toHaveLength(13);
        expect(nuxtSpecs).toHaveLength(allSpecs.length - 13);
        expect([...esbuildSpecs, ...nuxtSpecs].sort()).toEqual(allSpecs);
        expect(esbuildSpecs.every((file) => isEsbuildOnlyBrowserSpec(file))).toBe(true);
        expect(nuxtSpecs.every((file) => !isEsbuildOnlyBrowserSpec(file))).toBe(true);

        const plan = planBrowserIntegrationShards(allSpecs);
        expect(plan.map((entry) => entry.id)).toEqual(['esbuild-1', 'nuxt-1', 'nuxt-2', 'nuxt-3']);
        expect(plan.flatMap((entry) => entry.files).sort()).toEqual(allSpecs);

        const esbuildShard = plan[0]!;
        expect(esbuildShard).toMatchObject({
            id: 'esbuild-1',
            mode: 'esbuild',
            shard: 1,
            shardCount: 1,
            maxWorkers: 3,
            needsAppServer: false,
            needsTessdata: false,
            needsDjvu: false,
        });
        expect(esbuildShard.files.slice().sort()).toEqual(esbuildSpecs);

        const nuxtShards = plan.slice(1);
        expect(nuxtShards.every((entry) => entry.mode === 'nuxt' && entry.needsAppServer && entry.maxWorkers === 2)).toBe(true);
        const nuxtTotals = nuxtShards.map((entry) => entry.estimatedSeconds);
        expect(Math.max(...nuxtTotals) - Math.min(...nuxtTotals)).toBeLessThanOrEqual(25);
        const missingDurationWeights = allSpecs
            .map((file) => file.slice(file.lastIndexOf('/') + 1, -'.test.ts'.length))
            .filter((stem) => !BROWSER_SPEC_DURATION_SECONDS.has(stem));
        expect(
            missingDurationWeights,
            'Add measured durations to BROWSER_SPEC_DURATION_SECONDS in scripts/lib/browser-integration-shards.mjs',
        ).toEqual([]);
        expect(nuxtShards.filter((entry) => entry.needsDjvu)).toHaveLength(1);
        expect(
            nuxtShards
                .filter((entry) => entry.needsDjvu)
                .flatMap((entry) => entry.files)
                .filter((file) => DJVU_BROWSER_SPECS.includes(file)),
        ).toEqual([...DJVU_BROWSER_SPECS]);
        expect(
            nuxtShards
                .filter((entry) => entry.needsTessdata)
                .flatMap((entry) => entry.files)
                .filter((file) => TESSDATA_BROWSER_SPECS.includes(file))
                .sort(),
        ).toEqual([...TESSDATA_BROWSER_SPECS].sort());

        expect(planBrowserIntegrationShards([])).toEqual([]);
        expect(planBrowserIntegrationShards(esbuildSpecs.slice(0, 1)).map((entry) => entry.id)).toEqual(['esbuild-1']);
    });

    it('switches to per-worker Chromium when maxWorkers > 1 and parses runner flags cleanly', () => {
        expect(resolveRequestedMaxWorkers(['--maxWorkers=1'])).toBe(1);
        expect(resolveRequestedMaxWorkers(['--maxWorkers=2'])).toBe(2);
        expect(resolveRequestedMaxWorkers(['--max-workers', '3'])).toBe(3);
        expect(resolveRequestedMaxWorkers(['--reporter=verbose'])).toBeNull();

        expect(shouldLaunchSharedChromiumServer(['--maxWorkers=1'], {})).toBe(true);
        expect(shouldLaunchSharedChromiumServer(['--maxWorkers=2'], {})).toBe(false);
        expect(shouldLaunchSharedChromiumServer(['--max-workers', '3'], {})).toBe(false);
        expect(shouldLaunchSharedChromiumServer(['--maxWorkers=1'], { EVB_BROWSER_INTEGRATION_PER_WORKER_CHROMIUM: '1' })).toBe(false);
        expect(shouldLaunchSharedChromiumServer(['--maxWorkers=2'], { EVB_BROWSER_INTEGRATION_PER_WORKER_CHROMIUM: '0' })).toBe(true);

        expect(parseBrowserRunnerArgs(['--mode=esbuild', '--shard-count=1', '--maxWorkers=3'], {})).toEqual({
            mode: 'esbuild',
            shardCount: 1,
            vitestArgs: ['--maxWorkers=3'],
        });
        expect(parseBrowserRunnerArgs(['--mode', 'nuxt', '--maxWorkers=2'], { EVB_BROWSER_INTEGRATION_SHARD_COUNT: '2' })).toEqual({
            mode: 'nuxt',
            shardCount: 2,
            vitestArgs: ['--maxWorkers=2'],
        });
        expect(resolvePrebuiltNitroEntryPath({}, '/repo')).toBe(resolve('/repo', 'nuxt-output/server/index.mjs'));
        expect(resolvePrebuiltNitroEntryPath({ EVB_NUXT_OUTPUT_DIR: 'custom-output' }, '/repo')).toBe(
            resolve('/repo', 'custom-output/server/index.mjs'),
        );
    });
});
