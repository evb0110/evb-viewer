import {spawnSync} from 'node:child_process';
import {resolve} from 'node:path';
import {
    expandBrowserIntegrationShardMatrix,
    LANDING_BROWSER_ENTRY_TEST,
    listBrowserSpecs,
    selectBrowserShardSpecs,
} from '@scripts/lib/browser-integration-shards.mjs';
import {isNuxtAppReadyResponse} from '@scripts/run-browser-integration.mjs';
import {describe, expect, it} from 'vitest';

const shardNumbers = ['1', '2', '3', '4'];
const runner = resolve('scripts/run-browser-integration.mjs');

describe('browser integration shards', () => {
    it('covers every non-landing spec exactly once and spreads the four slowest specs', () => {
        const specs = listBrowserSpecs();
        const shards = shardNumbers.map((number) => selectBrowserShardSpecs(JSON.stringify(specs), number));
        const slowest = /\/(?:browserScanCleanupUi|browserDjvuConversionUi|browserPanelCompilePrewarm|documentReadingViewUi)\.test\.ts$/u;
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
            env: {...process.env, EVB_BROWSER_INTEGRATION_SPECS: scoped, EVB_BROWSER_INTEGRATION_SHARD: '2'},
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
            headers: {'content-type': 'text/plain'},
        });
        expect(isNuxtAppReadyResponse(playwrightPlainResponse, 'Running')).toBe(false);

        const loadingHtmlResponse = new Response('<!DOCTYPE html><html><body>Loading...</body></html>', {
            status: 200,
            headers: {'content-type': 'text/html; charset=utf-8'},
        });
        expect(isNuxtAppReadyResponse(loadingHtmlResponse, '<!DOCTYPE html><html><body>Loading...</body></html>')).toBe(false);

        const errorNuxtResponse = new Response('<div id="__nuxt"></div>', {
            status: 503,
            headers: {'content-type': 'text/html; charset=utf-8'},
        });
        expect(isNuxtAppReadyResponse(errorNuxtResponse, '<div id="__nuxt"></div>')).toBe(false);

        const nuxtAppResponse = new Response('<!DOCTYPE html><html><body><div id="__nuxt"></div></body></html>', {
            status: 200,
            headers: {'content-type': 'text/html; charset=utf-8'},
        });
        expect(isNuxtAppReadyResponse(nuxtAppResponse, '<!DOCTYPE html><html><body><div id="__nuxt"></div></body></html>')).toBe(true);
    });
});
